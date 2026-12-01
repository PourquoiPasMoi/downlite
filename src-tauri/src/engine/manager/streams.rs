//! Adding streams (HLS, DASH): list the qualities of a manifest for the Add
//! dialog, then create the downloads for the one that was chosen.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::*;
use crate::engine::model::StreamTask;
use crate::engine::resolve::{self, Manifest, Track};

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
                    stream: Some(StreamTask {
                        kind: track.kind.into(),
                        source: track.source.clone(),
                        role: (*role).into(),
                        parts: plan.parts.len() as u32,
                        done: String::new(),
                        duration: plan.durations.iter().sum(),
                        bandwidth: track.bandwidth,
                        note,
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
