//! Adding streams (HLS, DASH): list the qualities of a manifest for the Add
//! dialog, then create the downloads for the one that was chosen.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::*;
use crate::engine::model::StreamTask;
use crate::engine::resolve::{self, Manifest, Track};
use crate::engine::tube::{self, Found};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChoiceInfo {
    pub label: String,
    pub height: u32,
    pub bandwidth: u64,
    /// Rough size from the announced bit rate and the length.
    pub size: Option<u64>,
    /// Name of the audio that comes as a second file, if it does.
    pub audio: Option<String>,
    /// The stream is one plain file, downloaded like any other address.
    pub direct: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamInfo {
    /// hls | dash
    pub kind: String,
    pub title: String,
    pub duration: f64,
    pub video_ext: String,
    pub choices: Vec<ChoiceInfo>,
    /// Where a file of this kind is saved by default.
    pub suggested_dir: String,
    pub category: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamRequest {
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub choice: usize,
    /// Also download the audio that comes as a separate stream.
    #[serde(default)]
    pub with_audio: bool,
    pub file_name: Option<String>,
    pub save_dir: Option<String>,
    #[serde(default = "yes")]
    pub start: bool,
    pub login: Option<LoginInput>,
}

fn yes() -> bool {
    true
}

/// One way to save a video, for the quality menus (the Add window, the
/// button on the browser's player).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoOption {
    /// Handed back in `VideoRequest::option`.
    pub id: String,
    /// "1080p50", "Audio only", "Original quality"
    pub label: String,
    /// "MP4", "M4A · 130 kbps", "sound as a second file"
    pub detail: String,
    pub height: u32,
    pub size: Option<u64>,
    pub ext: String,
    pub audio_only: bool,
}

/// What DownLite found behind a video address.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoInfo {
    /// youtube | hls | dash | file
    pub source: String,
    /// The address to download from (not always the one that was asked about).
    pub url: String,
    /// The page the video was found on, when it was found by reading a page.
    pub page: Option<String>,
    pub title: String,
    pub duration: f64,
    pub options: Vec<VideoOption>,
    pub suggested_dir: String,
}

/// Download one option of a `VideoInfo`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoRequest {
    pub source: String,
    pub url: String,
    #[serde(default)]
    pub page: Option<String>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub option: String,
    pub file_name: Option<String>,
    pub save_dir: Option<String>,
    #[serde(default = "yes")]
    pub start: bool,
}

/// The browser's headers, with the page the video is on as the referrer when none is set.
fn with_page(headers: &[(String, String)], page: Option<&str>) -> Vec<(String, String)> {
    let mut h = headers.to_vec();
    if let Some(p) = page {
        if !h.iter().any(|(k, _)| k.eq_ignore_ascii_case("referer")) {
            h.push(("Referer".into(), p.to_string()));
        }
    }
    h
}

/// File extensions a stream's name may already carry; the right one replaces it.
const MEDIA_EXTS: [&str; 12] = ["ts", "mp4", "m4v", "mkv", "webm", "m4a", "aac", "mp3", "mov", "m3u8", "mpd", "mts"];

fn stem_of(name: &str) -> String {
    let p = Path::new(name);
    match p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()) {
        Some(e) if MEDIA_EXTS.contains(&e.as_str()) => p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        _ => name.to_string(),
    }
}

impl DownloadManager {
    pub(crate) fn tube_host(&self) -> String {
        self.tube_host.lock().unwrap().clone().unwrap_or_else(|| tube::HOST.to_string())
    }

    /// Tests point the YouTube reader at a local server.
    #[doc(hidden)]
    pub fn set_tube_host(&self, url: Option<String>) {
        *self.tube_host.lock().unwrap() = url;
    }

    /// What can be saved from a video address, whatever it is: a YouTube
    /// page, a stream manifest, a video file, or a page with one of those in
    /// it. `kind` is what the browser extension already knows (hls, dash,
    /// media, page), `title` the name of the page the video is on.
    pub async fn video_info(
        &self,
        url: &str,
        headers: &[(String, String)],
        kind: Option<&str>,
        title: Option<&str>,
    ) -> Result<VideoInfo, String> {
        let url = url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("Videos are saved from web addresses (http or https)".into());
        }
        let title = title.map(str::trim).filter(|t| !t.is_empty());
        let manifest = stream_kind(None, "", url);
        let (source, target, page): (String, String, Option<String>) = if let Some(id) = tube::video_id(url) {
            ("youtube".into(), id, None)
        } else if let Some(k) = kind.filter(|k| matches!(*k, "hls" | "dash")).map(str::to_string).or(manifest) {
            (k, url.to_string(), None)
        } else if kind == Some("media") {
            ("file".into(), url.to_string(), None)
        } else {
            let f = resolve::fetch_text(self, url, headers, None).await.map_err(|e| match e.msg.as_str() {
                m if m.contains("far too large") => "DownLite found no video it can save on this page".to_string(),
                m => m.to_string(),
            })?;
            match tube::scan_page(&f.text, &f.url) {
                Some(Found::YouTube(id)) => ("youtube".into(), id, None),
                Some(Found::Stream(k, u)) => (k.into(), u, Some(f.url.to_string())),
                Some(Found::File(u)) => ("file".into(), u, Some(f.url.to_string())),
                None => return Err("DownLite found no video it can save on this page".into()),
            }
        };
        let headers = with_page(headers, page.as_deref());
        match source.as_str() {
            "youtube" => {
                let v = tube::extract(&self.client(), &self.tube_host(), &target, 0).await.map_err(|e| e.msg)?;
                let options: Vec<VideoOption> = tube::choices(&v)
                    .into_iter()
                    .map(|c| VideoOption { id: c.id, label: c.label, detail: c.detail, height: c.height, size: Some(c.size), ext: c.ext.into(), audio_only: c.audio_only })
                    .collect();
                if options.is_empty() {
                    return Err("YouTube listed no file DownLite can save for this video".into());
                }
                let (_, dir) = self.resolve(&format!("{}.{}", sanitize_filename(&v.title), options[0].ext));
                Ok(VideoInfo { source, url: tube::watch_url(&v.id), page: None, title: v.title, duration: v.duration, options, suggested_dir: dir.to_string_lossy().to_string() })
            }
            "file" => {
                let p = self.probe_url(&target, &headers, None).await.map_err(|e| e.split(LOGIN_MARK).next().unwrap_or("").to_string())?;
                if p.content_type.as_deref().is_some_and(|c| c.starts_with("text/")) {
                    return Err("DownLite found no video it can save on this page".into());
                }
                let ext = Path::new(&p.file_name).extension().map(|e| e.to_string_lossy().to_lowercase()).filter(|e| MEDIA_EXTS.contains(&e.as_str())).unwrap_or_else(|| "mp4".into());
                let name = title.map(sanitize_filename).unwrap_or_else(|| stem_of(&p.file_name));
                Ok(VideoInfo {
                    source,
                    url: target,
                    page,
                    title: name,
                    duration: 0.0,
                    options: vec![VideoOption { id: "0".into(), label: "Original quality".into(), detail: ext.to_uppercase(), height: 0, size: p.total_size, ext, audio_only: false }],
                    suggested_dir: p.suggested_dir,
                })
            }
            _ => {
                let s = self.inspect_stream(&target, &headers, None).await.map_err(|e| e.split(LOGIN_MARK).next().unwrap_or("").to_string())?;
                let options = s
                    .choices
                    .iter()
                    .enumerate()
                    .map(|(i, c)| VideoOption {
                        id: i.to_string(),
                        label: c.label.clone(),
                        detail: if c.audio.is_some() { "sound as a second file".into() } else { s.video_ext.to_uppercase() },
                        height: c.height,
                        size: c.size,
                        ext: s.video_ext.clone(),
                        audio_only: false,
                    })
                    .collect();
                Ok(VideoInfo { source, url: target, page, title: title.map(str::to_string).unwrap_or(s.title), duration: s.duration, options, suggested_dir: s.suggested_dir })
            }
        }
    }

    /// Download the option that was picked from a `VideoInfo`.
    pub async fn add_video(self: &Arc<Self>, req: VideoRequest) -> Result<Vec<DownloadView>, String> {
        let headers = with_page(&req.headers, req.page.as_deref());
        let named = req.file_name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
        match req.source.as_str() {
            "youtube" => self.add_youtube(&req, named).await.map(|d| vec![d]),
            "hls" | "dash" => {
                let choice = req.option.parse().map_err(|_| "That quality is not in the list".to_string())?;
                self.add_stream(StreamRequest { url: req.url, headers, choice, with_audio: true, file_name: named, save_dir: req.save_dir, start: req.start, login: None }).await
            }
            "file" => {
                // a name without a file type gets the one the address has
                let named = match named {
                    Some(n) if !Path::new(&n).extension().is_some_and(|e| MEDIA_EXTS.contains(&e.to_string_lossy().to_lowercase().as_str())) => {
                        let ext = reqwest::Url::parse(&req.url).ok().and_then(|u| Path::new(u.path()).extension().map(|e| e.to_string_lossy().to_lowercase()));
                        Some(match ext {
                            Some(e) if MEDIA_EXTS.contains(&e.as_str()) => format!("{n}.{e}"),
                            _ => n,
                        })
                    }
                    n => n,
                };
                self.add(req.url, named, req.save_dir, req.start, headers).await.map(|d| vec![d])
            }
            _ => Err("DownLite does not know this kind of video".into()),
        }
    }

    /// A YouTube video as a row like any other: its parts are downloaded over
    /// several connections, then picture and sound are joined into one file.
    async fn add_youtube(self: &Arc<Self>, req: &VideoRequest, named: Option<String>) -> Result<DownloadView, String> {
        let id = tube::video_id(&req.url).ok_or("This is not the address of a YouTube video")?;
        let v = tube::extract(&self.client(), &self.tube_host(), &id, 0).await.map_err(|e| e.msg)?;
        let choice = tube::choices(&v).into_iter().find(|c| c.id == req.option).ok_or("That quality is not in the list")?;
        let t = tube::tracks(&v, &choice.id)?;
        let stem = stem_of(&named.map(|n| sanitize_filename(&n)).unwrap_or_else(|| sanitize_filename(&v.title)));
        let name = format!("{stem}.{}", choice.ext);
        let (category, default_dir) = self.resolve(&name);
        let dir = req.save_dir.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or(default_dir);
        let job = {
            let mut jobs = self.jobs.lock().unwrap();
            let taken: Vec<String> = jobs
                .values()
                .filter_map(|j| {
                    let r = j.rec.lock().unwrap();
                    (r.status != Status::Completed && same_dir(Path::new(&r.save_dir), &dir)).then(|| r.file_name.clone())
                })
                .collect();
            let name = unique_name(&dir, &name, &taken);
            let rec = DownloadRecord {
                id: uuid::Uuid::new_v4().to_string(),
                url: tube::watch_url(&id),
                // YouTube's file servers want none of the browser's headers
                headers: Vec::new(),
                file_name: name,
                save_dir: dir.to_string_lossy().to_string(),
                total_size: Some(t.total),
                resumable: true,
                segments: Vec::new(),
                status: if req.start { Status::Queued } else { Status::Paused },
                error: None,
                category,
                created_at: now_ms(),
                completed_at: None,
                expected_hash: None,
                hash_ok: None,
                resume: false,
                speed_limit_kbps: 0,
                auth_host: None,
                page: None,
                stream: Some(StreamTask {
                    kind: "youtube".into(),
                    source: choice.id.clone(),
                    role: String::new(),
                    parts: t.plan.parts.len() as u32,
                    done: String::new(),
                    duration: v.duration,
                    bandwidth: 0,
                    note: Some(if choice.audio_only {
                        format!("YouTube, sound only ({}). Stop and Resume lose almost nothing", choice.detail)
                    } else {
                        format!("YouTube, {} ({}). Picture and sound are downloaded in parts and joined into one file by DownLite", choice.label, choice.detail)
                    }),
                    mark: t.mark,
                }),
            };
            let job = Job::new(rec.clone());
            jobs.insert(rec.id.clone(), job.clone());
            job
        };
        self.changed();
        self.save_records();
        if req.start {
            self.pump();
        }
        Ok(view_of(&job))
    }

    async fn manifest(
        &self,
        url: &str,
        headers: &[(String, String)],
        typed: Option<&LoginInput>,
    ) -> Result<(Manifest, Option<String>), String> {
        let key = host_key(url);
        let login = typed
            .map(|t| Login { user: t.user.clone(), password: t.password.clone() })
            .or_else(|| key.as_deref().and_then(|k| self.login_for(k)));
        match resolve::load_manifest(self, url, headers, login.as_ref()).await {
            Ok(m) => Ok((m, if login.is_some() { key } else { None })),
            Err(e) if e.starts_with("Login required") => Err(login_error(key, "", login.is_some())),
            Err(e) => Err(e),
        }
    }

    /// What the stream at `url` offers: its qualities, and whether the sound is a separate file.
    pub async fn inspect_stream(
        &self,
        url: &str,
        headers: &[(String, String)],
        login: Option<&LoginInput>,
    ) -> Result<StreamInfo, String> {
        let (m, auth) = self.manifest(url, headers, login).await?;
        if let (Some(l), Some(key)) = (login, auth.as_deref()) {
            self.keep_login(key, l)?;
        }
        let (category, dir) = self.resolve(&format!("{}.{}", sanitize_filename(&m.title), m.video_ext));
        Ok(StreamInfo {
            suggested_dir: dir.to_string_lossy().to_string(),
            category,
            kind: m.kind.into(),
            title: m.title.clone(),
            duration: m.duration,
            video_ext: m.video_ext.into(),
            choices: m
                .choices
                .iter()
                .map(|c| ChoiceInfo {
                    label: c.label.clone(),
                    height: c.height,
                    bandwidth: c.bandwidth,
                    size: (c.bandwidth > 0 && m.duration > 0.0).then(|| (c.bandwidth as f64 * m.duration / 8.0) as u64),
                    audio: c.audio.as_ref().map(|(_, n)| n.clone()),
                    direct: c.video.direct,
                })
                .collect(),
        })
    }

    /// Create the download of the chosen quality, and a second one for the
    /// audio when it is a separate stream and the person wants it. Returns the
    /// downloads in the order video, audio.
    pub async fn add_stream(self: &Arc<Self>, req: StreamRequest) -> Result<Vec<DownloadView>, String> {
        let (m, auth_host) = self.manifest(&req.url, &req.headers, req.login.as_ref()).await?;
        if let (Some(l), Some(key)) = (req.login.as_ref(), auth_host.as_deref()) {
            self.keep_login(key, l)?;
        }
        let choice = m.choices.get(req.choice).ok_or("That quality is not in the list")?.clone();
        let wanted_audio = if req.with_audio { choice.audio.clone() } else { None };

        // one plain file behind the manifest: an ordinary download
        if choice.video.direct {
            let mut out = Vec::new();
            out.push(self.add(choice.video.url.clone(), req.file_name.clone(), req.save_dir.clone(), req.start, req.headers.clone()).await?);
            if let Some((t, _)) = wanted_audio.filter(|(t, _)| t.direct) {
                out.push(self.add(t.url, None, req.save_dir.clone(), req.start, req.headers.clone()).await?);
            }
            return Ok(out);
        }

        let login = auth_host.as_deref().and_then(|k| self.login_for(k));
        let mut tracks: Vec<(Track, &'static str, String)> = vec![(choice.video.clone(), "video", String::new())];
        if let Some((t, name)) = &wanted_audio {
            tracks.push((t.clone(), "audio", name.clone()));
        }
        // read each track's own manifest: part count, length, file type
        let mut plans = Vec::new();
        for (t, role, _) in &tracks {
            let task = StreamTask { kind: t.kind.into(), source: t.source.clone(), role: (*role).into(), ..Default::default() };
            let plan = resolve::build_plan(self, &m.url, &req.headers, login.as_ref(), &task).await.map_err(|e| e.msg)?;
            plans.push(plan);
        }

        let title = req
            .file_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(|n| sanitize_filename(n))
            .unwrap_or_else(|| sanitize_filename(&m.title));
        let stem = stem_of(&title);
        let video_name = format!("{stem}.{}", plans[0].ext);
        let audio_name = plans.get(1).map(|p| format!("{stem} (audio).{}", p.ext));

        let (_, default_dir) = self.resolve(&video_name);
        let dir = req
            .save_dir
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or(default_dir);

        let mut views = Vec::new();
        {
            let mut jobs = self.jobs.lock().unwrap();
            let mut taken: Vec<String> = jobs
                .values()
                .filter_map(|j| {
                    let r = j.rec.lock().unwrap();
                    (r.status != Status::Completed && same_dir(Path::new(&r.save_dir), &dir)).then(|| r.file_name.clone())
                })
                .collect();
            // the two files share a numbered name when the name is taken
            let mut base = stem.clone();
            let mut n = 1;
            loop {
                let a = format!("{base}.{}", plans[0].ext);
                let b = audio_name.as_ref().map(|_| format!("{base} (audio).{}", plans[1].ext));
                let clash = |name: &str| {
                    dir.join(name).exists()
                        || crate::engine::util::part_path(&dir.join(name)).exists()
                        || taken.iter().any(|t| t.eq_ignore_ascii_case(name))
                };
                if !clash(&a) && !b.as_deref().is_some_and(clash) {
                    break;
                }
                base = format!("{stem} ({n})");
                n += 1;
            }
            let names: Vec<String> = std::iter::once(format!("{base}.{}", plans[0].ext))
                .chain(audio_name.as_ref().map(|_| format!("{base} (audio).{}", plans[1].ext)))
                .collect();
            taken.extend(names.iter().cloned());
            let created = now_ms();
            for (i, ((track, role, label), plan)) in tracks.iter().zip(&plans).enumerate() {
                let name = names[i].clone();
                let note = match (*role, names.get(1), choice.audio.as_ref()) {
                    ("video", Some(a), _) => Some(format!(
                        "The sound of this video is a separate stream. DownLite saves it as a second file next to this one, \"{a}\". The two are not joined into one file, because that needs a program like ffmpeg, which DownLite does not include"
                    )),
                    ("video", None, Some((_, a))) if req.with_audio == false => Some(format!(
                        "This stream keeps its sound ({a}) apart from the picture, and you chose not to download it. This file has no sound"
                    )),
                    ("audio", _, _) => Some(format!(
                        "This is the sound ({label}) of \"{}\", saved as a separate file. Play both together, or join them with a program like ffmpeg",
                        names[0]
                    )),
                    _ => None,
                };
                let (category, _) = self.resolve(&name);
                let rec = DownloadRecord {
                    id: uuid::Uuid::new_v4().to_string(),
                    url: track.url.clone(),
                    headers: req.headers.clone(),
                    file_name: name,
                    save_dir: dir.to_string_lossy().to_string(),
                    total_size: None,
                    resumable: true,
                    segments: Vec::new(),
                    status: if req.start { Status::Queued } else { Status::Paused },
                    error: None,
                    category,
                    // keep the video above its audio in the list
                    created_at: created + i as u64,
                    completed_at: None,
                    expected_hash: None,
                    hash_ok: None,
                    resume: false,
                    speed_limit_kbps: 0,
                    auth_host: auth_host.clone(),
                    page: None,
                    stream: Some(StreamTask {
                        kind: track.kind.into(),
                        source: track.source.clone(),
                        role: (*role).into(),
                        parts: plan.parts.len() as u32,
                        done: String::new(),
                        duration: plan.durations.iter().sum(),
                        bandwidth: track.bandwidth,
                        note,
                        mark: String::new(),
                    }),
                };
                let job = Job::new(rec.clone());
                jobs.insert(rec.id.clone(), job.clone());
                views.push(view_of(&job));
            }
        }
        self.changed();
        self.save_records();
        if req.start {
            self.pump();
        }
        Ok(views)
    }
}
