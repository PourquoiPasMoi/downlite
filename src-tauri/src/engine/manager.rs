use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local};
use reqwest::Client;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::checksum::{self, Hashes};
use super::creds::{CredStore, Login, PROXY_KEY};
use super::limiter::Limiter;
use super::model::{
    default_categories, DownloadRecord, DownloadView, LoginInput, ProbeInfo, SegmentView, Settings, Status,
    ACCENTS, CATEGORY_ICONS, GENERAL, PROXY_KINDS, PROXY_MODES, THEMES,
};
use super::net;
use super::probe::{probe_typed, Probe, ProbeError};
use super::store;
use super::util::{
    check_folder, classify, folder_path, host_key, normalize_ext, now_ms, sanitize_filename, unique_name,
};
use super::worker::{self, RunError};

mod streams;
pub use streams::{ChoiceInfo, StreamInfo, StreamRequest, VideoInfo, VideoOption, VideoRequest};

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// How the engine reports back to the host (UI, tray, notifications).
/// Only `updated` is required; a plain closure works for tests.
pub trait EngineEvents: Send + Sync + 'static {
    /// Full list, at most every 500 ms, whenever something changed.
    fn updated(&self, list: Vec<DownloadView>);
    fn finished(&self, _download: &DownloadView) {}
    fn failed(&self, _download: &DownloadView) {}
    /// A scheduled run has nothing left to do; `action` is the configured
    /// on-complete action (none | exit | sleep | shutdown).
    fn schedule_done(&self, _action: &str) {}
    /// A checksum calculation started, moved on, finished or failed.
    fn checksum(&self, _id: &str, _state: &ChecksumState) {}
    /// The finished file does not match the checksum that was expected.
    fn hash_mismatch(&self, _download: &DownloadView) {}
    /// Torrents (which the engine does not know) that are still downloading.
    /// A seeding torrent counts as finished.
    fn others_busy(&self) -> bool {
        false
    }
    /// The one-shot "when everything finishes" action is due (exit | sleep | shutdown).
    fn finish_action(&self, _action: &str) {}
    /// The one-shot action was set, or reset to "none" after it ran.
    fn finish_action_changed(&self, _action: &str) {}
    /// The global download limit in force changed (KiB/s, 0 = unlimited): the
    /// setting was edited, or a time range of the bandwidth schedule began or
    /// ended. Torrents follow it.
    fn speed_limit_changed(&self, _kbps: u64) {}
}

/// The one-shot "when everything finishes" choice.
struct FinishState {
    /// none | exit | sleep | shutdown
    action: String,
    /// Something was running since it was chosen, so its end counts.
    seen_busy: bool,
    /// Consecutive idle checks; the action waits for two, so a download that
    /// is about to be picked from the queue is not mistaken for the end.
    idle_checks: u32,
}

/// Progress of a checksum calculation, for the details panel.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChecksumState {
    pub id: String,
    pub running: bool,
    pub done: u64,
    pub total: u64,
    pub result: Option<Hashes>,
    pub error: Option<String>,
}

struct CheckJob {
    cancel: AtomicBool,
    state: Mutex<ChecksumState>,
}

/// Things a new download can carry besides its address.
#[derive(Debug, Clone, Default)]
pub struct AddOptions {
    /// Checksum to verify when the download finishes (MD5, SHA-1 or SHA-256, hex).
    pub expected_hash: Option<String>,
    /// The login typed in the prompt, when the server asked for one.
    pub login: Option<LoginInput>,
    /// The page the address was found on, see `DownloadRecord::page`.
    pub page: Option<String>,
}

/// Separates the parts of an error that asks for a login: the sentence for
/// people, then "login", the server, the realm and whether a login was refused.
/// The window turns it into the login prompt.
pub const LOGIN_MARK: char = '\u{1f}';

fn login_error(host: Option<String>, realm: &str, rejected: bool) -> String {
    let say = if rejected { "The server refused that user name or password" } else { "This address needs a login" };
    let m = LOGIN_MARK;
    format!("{say}{m}login{m}{}{m}{}{m}{}", host.unwrap_or_default(), realm.replace(m, ""), u8::from(rejected))
}

impl<F: Fn(Vec<DownloadView>) + Send + Sync + 'static> EngineEvents for F {
    fn updated(&self, list: Vec<DownloadView>) {
        self(list)
    }
}

/// One download plus its runtime state.
pub(crate) struct Job {
    pub rec: Mutex<DownloadRecord>,
    pub cancel: Mutex<Option<CancellationToken>>,
    pub conns: AtomicUsize,
    speed: Mutex<SpeedMeter>,
    hash_checking: AtomicBool,
    /// "Try now" while the download waits for the connection.
    wake: tokio::sync::Notify,
    /// This download's own limit, on top of the global one.
    pub limiter: Limiter,
    /// A stream or helper program counts its bytes itself: the speed is read
    /// from these instead of from the segments (which hold estimates).
    live: AtomicBool,
    live_bytes: std::sync::atomic::AtomicU64,
}

struct SpeedMeter {
    last_bytes: u64,
    last_at: Instant,
    value: f64,
}

impl Job {
    fn new(rec: DownloadRecord) -> Arc<Self> {
        let bytes = rec.downloaded();
        let limit = rec.speed_limit_kbps;
        Arc::new(Self {
            rec: Mutex::new(rec),
            cancel: Mutex::new(None),
            conns: AtomicUsize::new(0),
            speed: Mutex::new(SpeedMeter { last_bytes: bytes, last_at: Instant::now(), value: 0.0 }),
            hash_checking: AtomicBool::new(false),
            wake: tokio::sync::Notify::new(),
            limiter: Limiter::new(limit * 1024),
            live: AtomicBool::new(false),
            live_bytes: std::sync::atomic::AtomicU64::new(0),
        })
    }
    pub(crate) fn live_on(&self, on: bool) {
        self.live.store(on, Ordering::Relaxed);
    }
    pub(crate) fn set_live_bytes(&self, n: u64) {
        self.live_bytes.store(n, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct SchedulerState {
    /// "YYYY-MM-DD HH:MM" of the last start / stop trigger, so each fires once.
    last_start: String,
    last_stop: String,
    /// A run started by the scheduler is in progress.
    running: bool,
}

pub struct DownloadManager {
    events: Box<dyn EngineEvents>,
    client: Mutex<Client>,
    creds: CredStore,
    /// Logins typed without "remember": kept until the app closes.
    session_logins: Mutex<HashMap<String, Login>>,
    records_path: PathBuf,
    settings_path: PathBuf,
    jobs: Mutex<HashMap<String, Arc<Job>>>,
    settings: Mutex<Settings>,
    pub(crate) limiter: Limiter,
    dirty: AtomicBool,
    scheduler: Mutex<SchedulerState>,
    checks: Mutex<HashMap<String, Arc<CheckJob>>>,
    finish: Mutex<FinishState>,
    /// First and longest wait between tries when the connection is down.
    reconnect: Mutex<(Duration, Duration)>,
    /// Milliseconds before the first retry of a failed request; doubles up to 16x.
    retry_unit_ms: std::sync::atomic::AtomicU64,
    /// The global limit last handed to the limiter and the torrents (KiB/s).
    applied_limit: std::sync::atomic::AtomicU64,
    /// Minutes added to the clock when the speed schedule is read (tests only).
    clock_offset_min: std::sync::atomic::AtomicI64,
    /// Where YouTube's player service is (tests point it at a local server).
    tube_host: Mutex<Option<String>>,
}

impl DownloadManager {
    pub fn new(
        events: Box<dyn EngineEvents>,
        data_dir: PathBuf,
        default_download_dir: PathBuf,
    ) -> Arc<Self> {
        let records_path = data_dir.join("downloads.json");
        let settings_path = data_dir.join("settings.json");

        let mut settings: Settings = store::load(&settings_path).unwrap_or_default();
        if settings.download_dir.trim().is_empty() {
            settings.download_dir = default_download_dir.to_string_lossy().to_string();
        }
        clamp_settings(&mut settings);
        if check_categories(&mut settings).is_err() {
            settings.categories = default_categories();
            settings.general_folder.clear();
        }

        let records: Vec<DownloadRecord> = store::load(&records_path).unwrap_or_default();
        let mut jobs = HashMap::new();
        for mut rec in records {
            // Nothing survives a restart as "running": it comes back stopped, or
            // queued again when the person wants unfinished downloads resumed.
            // (A status that is still "running" in the file means the app was
            // killed, which counts as running too.)
            let was_running = rec.resume
                || rec.status.is_active()
                || matches!(rec.status, Status::Queued | Status::Waiting);
            rec.resume = false;
            if was_running {
                rec.status = if settings.resume_on_start { Status::Queued } else { Status::Paused };
            }
            jobs.insert(rec.id.clone(), Job::new(rec));
        }

        net::init();
        let creds = CredStore::open(data_dir.join("credentials.json"));
        settings.proxy.password.clear();
        settings.proxy.password_set = creds.has(PROXY_KEY);
        let client = build_client(&settings, &creds).unwrap_or_else(|e| {
            // A damaged proxy setting must not keep the app from starting.
            eprintln!("proxy: {e}");
            Client::builder().user_agent(USER_AGENT).build().expect("failed to build HTTP client")
        });

        let start_limit = effective_limit(&settings, 0);
        let limiter = Limiter::new(start_limit * 1024);
        let mgr = Arc::new(Self {
            events,
            client: Mutex::new(client),
            creds,
            session_logins: Mutex::new(HashMap::new()),
            records_path,
            settings_path,
            jobs: Mutex::new(jobs),
            settings: Mutex::new(settings),
            limiter,
            dirty: AtomicBool::new(true),
            scheduler: Mutex::new(SchedulerState::default()),
            checks: Mutex::new(HashMap::new()),
            finish: Mutex::new(FinishState { action: "none".into(), seen_busy: false, idle_checks: 0 }),
            reconnect: Mutex::new((Duration::from_secs(5), Duration::from_secs(300))),
            retry_unit_ms: std::sync::atomic::AtomicU64::new(1000),
            applied_limit: std::sync::atomic::AtomicU64::new(start_limit),
            clock_offset_min: std::sync::atomic::AtomicI64::new(0),
            tube_host: Mutex::new(None),
        });
        mgr.spawn_ticker();
        mgr
    }

    // ---------- queries ----------

    pub fn list(&self) -> Vec<DownloadView> {
        let jobs: Vec<Arc<Job>> = self.jobs.lock().unwrap().values().cloned().collect();
        let mut views: Vec<DownloadView> = jobs.iter().map(|j| view_of(j)).collect();
        views.sort_by_key(|v| v.created_at);
        views
    }

    /// Is this address already in the list (any state)?
    pub fn has_url(&self, url: &str) -> bool {
        let url = url.trim();
        self.jobs.lock().unwrap().values().any(|j| {
            let r = j.rec.lock().unwrap();
            r.url == url || r.page.as_deref() == Some(url)
        })
    }

    pub fn get(&self, id: &str) -> Option<DownloadView> {
        self.job(id).ok().map(|j| view_of(&j))
    }

    /// The list as saved to disk, for an export. Cookies and other headers
    /// the browser sent are left out: a backup file should be safe to share.
    pub fn export_records(&self) -> Vec<DownloadRecord> {
        let mut v: Vec<DownloadRecord> = self
            .jobs
            .lock()
            .unwrap()
            .values()
            .map(|j| {
                let mut r = j.rec.lock().unwrap().clone();
                r.headers.clear();
                r.auth_host = None;
                r
            })
            .collect();
        v.sort_by_key(|r| r.created_at);
        v
    }

    /// Add downloads from an export. An address that is already in the list
    /// (in any state) is skipped. Finished ones stay finished; the rest come
    /// back stopped and start again from zero, because their partial files are
    /// not part of the backup. Returns (added, skipped).
    pub fn import_records(&self, records: Vec<DownloadRecord>) -> (usize, usize) {
        let (mut added, mut skipped) = (0, 0);
        {
            let mut jobs = self.jobs.lock().unwrap();
            let key_of = |r: &DownloadRecord| {
                format!("{}|{}", r.url.trim(), r.stream.as_ref().map(|s| s.source.as_str()).unwrap_or(""))
            };
            let mut known: std::collections::HashSet<String> =
                jobs.values().map(|j| key_of(&j.rec.lock().unwrap())).collect();
            for mut r in records {
                r.url = r.url.trim().to_string();
                if r.url.is_empty() || r.file_name.trim().is_empty() || jobs.contains_key(&r.id) || !known.insert(key_of(&r)) {
                    skipped += 1;
                    continue;
                }
                r.headers.clear();
                r.auth_host = None;
                r.file_name = sanitize_filename(&r.file_name);
                if r.status != Status::Completed {
                    r.status = Status::Paused;
                    r.segments.clear();
                    r.error = None;
                    r.completed_at = None;
                    r.hash_ok = None;
                    if let Some(t) = r.stream.as_mut() {
                        t.done.clear(); // the parts are not part of a backup
                    }
                }
                jobs.insert(r.id.clone(), Job::new(r));
                added += 1;
            }
        }
        if added > 0 {
            self.changed();
            self.save_records();
        }
        (added, skipped)
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// The HTTP client, with the proxy the settings ask for.
    pub(crate) fn client(&self) -> Client {
        self.client.lock().unwrap().clone()
    }

    /// A client for the update check: its own name, the same proxy.
    pub fn updater_client(&self, user_agent: &str, connect_timeout: Duration) -> Result<Client, String> {
        let proxy = self.settings.lock().unwrap().proxy.clone();
        let password = self.creds.get(PROXY_KEY).map(|l| l.password).unwrap_or_default();
        net::client(&proxy, &password, user_agent, connect_timeout)
    }

    /// The login to send to this server, if one is known: typed this session or remembered.
    pub(crate) fn login_for(&self, host_key: &str) -> Option<Login> {
        self.session_logins.lock().unwrap().get(host_key).cloned().or_else(|| self.creds.get(host_key))
    }

    /// Keep a login that worked: for good (encrypted) or until the app closes.
    fn keep_login(&self, host_key: &str, login: &LoginInput) -> Result<(), String> {
        let l = Login { user: login.user.clone(), password: login.password.clone() };
        if login.remember {
            self.creds.set(host_key, &l)?;
            self.session_logins.lock().unwrap().remove(host_key);
        } else {
            self.session_logins.lock().unwrap().insert(host_key.to_string(), l);
        }
        Ok(())
    }

    /// Servers whose login is remembered, with the user name.
    pub fn saved_logins(&self) -> Vec<(String, String)> {
        self.creds.list()
    }

    pub fn forget_login(&self, host_key: &str) {
        self.creds.remove(host_key);
        self.session_logins.lock().unwrap().remove(host_key);
    }

    /// Ask the server about the address. When it wants a login (HTTP Basic),
    /// try the one typed in the prompt, else the one known for that server; if
    /// there is none, or it is refused, the error carries what the prompt needs.
    /// Returns the probe and, when a login was used, the server it belongs to.
    pub(crate) async fn probe_login(
        &self,
        url: &str,
        headers: &[(String, String)],
        typed: Option<&LoginInput>,
    ) -> Result<(Probe, Option<String>), String> {
        let client = self.client();
        let key = host_key(url);
        match probe_typed(&client, url, headers, None).await {
            Ok(p) => Ok((p, None)),
            Err(ProbeError::Login { realm, .. }) => {
                let known = typed
                    .map(|t| Login { user: t.user.clone(), password: t.password.clone() })
                    .or_else(|| key.as_deref().and_then(|k| self.login_for(k)));
                let Some(login) = known else { return Err(login_error(key, &realm, false)) };
                match probe_typed(&client, url, headers, Some(&login)).await {
                    Ok(p) => Ok((p, key)),
                    Err(ProbeError::Login { realm, .. }) => Err(login_error(key, &realm, true)),
                    Err(e) => Err(e.to_string()),
                }
            }
            Err(e) => Err(e.to_string()),
        }
    }

    pub async fn probe_url(
        &self,
        url: &str,
        headers: &[(String, String)],
        login: Option<&LoginInput>,
    ) -> Result<ProbeInfo, String> {
        let (p, _) = self.probe_login(url, headers, login).await?;
        let (category, dir) = self.resolve(&p.file_name);
        let stream = stream_kind(p.content_type.as_deref(), &p.file_name, &p.final_url);
        Ok(ProbeInfo {
            url: url.trim().to_string(),
            final_url: p.final_url,
            file_name: p.file_name,
            total_size: p.total_size,
            resumable: p.resumable,
            content_type: p.content_type,
            category,
            suggested_dir: dir.to_string_lossy().to_string(),
            stream,
        })
    }

    /// Category of a file and the folder it is saved in by default.
    pub(crate) fn resolve(&self, file_name: &str) -> (String, PathBuf) {
        let s = self.settings.lock().unwrap();
        let (name, folder) = match classify(&s.categories, file_name) {
            Some(c) => (c.name.clone(), c.folder.clone()),
            None => (GENERAL.to_string(), s.general_folder.clone()),
        };
        let base = PathBuf::from(&s.download_dir);
        let dir = if s.categorize { folder_path(&base, &folder) } else { base };
        (name, dir)
    }

    // ---------- commands ----------

    pub async fn add(
        self: &Arc<Self>,
        url: String,
        file_name: Option<String>,
        save_dir: Option<String>,
        start: bool,
        headers: Vec<(String, String)>,
    ) -> Result<DownloadView, String> {
        self.add_with(url, file_name, save_dir, start, headers, AddOptions::default()).await
    }

    pub async fn add_with(
        self: &Arc<Self>,
        url: String,
        file_name: Option<String>,
        save_dir: Option<String>,
        start: bool,
        headers: Vec<(String, String)>,
        opts: AddOptions,
    ) -> Result<DownloadView, String> {
        let expected_hash = match opts.expected_hash.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
            Some(h) => Some(
                checksum::parse_expected(h)
                    .ok_or("That is not a valid MD5, SHA-1 or SHA-256 checksum")?
                    .1,
            ),
            None => None,
        };
        let page = opts.page.as_deref().map(str::trim).filter(|p| !p.is_empty()).map(str::to_string);
        let headers = match &page {
            Some(p) => super::grab::with_referer(&headers, p),
            None => headers,
        };
        let (p, auth_host) = self.probe_login(&url, &headers, opts.login.as_ref()).await?;
        if let (Some(l), Some(key)) = (opts.login.as_ref(), auth_host.as_deref()) {
            self.keep_login(key, l)?;
        }
        let name = file_name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .map(|n| sanitize_filename(&n))
            .unwrap_or(p.file_name);
        let (category, default_dir) = self.resolve(&name);
        let dir = save_dir
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or(default_dir);

        let job = {
            let mut jobs = self.jobs.lock().unwrap();
            // Names reserved by unfinished downloads in the same folder.
            let taken: Vec<String> = jobs
                .values()
                .filter_map(|j| {
                    let r = j.rec.lock().unwrap();
                    (r.status != Status::Completed && same_dir(Path::new(&r.save_dir), &dir))
                        .then(|| r.file_name.clone())
                })
                .collect();
            let name = unique_name(&dir, &name, &taken);
            let rec = DownloadRecord {
                id: uuid::Uuid::new_v4().to_string(),
                url: url.trim().to_string(),
                headers,
                file_name: name,
                save_dir: dir.to_string_lossy().to_string(),
                total_size: p.total_size,
                resumable: p.resumable,
                segments: Vec::new(),
                status: if start { Status::Queued } else { Status::Paused },
                error: None,
                category,
                created_at: now_ms(),
                completed_at: None,
                expected_hash,
                hash_ok: None,
                resume: false,
                speed_limit_kbps: 0,
                auth_host,
                stream: None,
                page,
            };
            let job = Job::new(rec.clone());
            jobs.insert(rec.id.clone(), job.clone());
            job
        };

        self.changed();
        self.save_records();
        if start {
            self.pump();
        }
        Ok(view_of(&job))
    }

    /// Add files the link grabber already asked the server about, in their
    /// order, without asking again. `save_dir`: one folder for all of them,
    /// else each goes to the folder of its category.
    pub fn add_grabbed(
        self: &Arc<Self>,
        files: Vec<super::grab::GrabFile>,
        save_dir: Option<String>,
        headers: Vec<(String, String)>,
        start: bool,
    ) -> Vec<DownloadView> {
        let one_dir = save_dir.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()).map(PathBuf::from);
        let mut made = Vec::new();
        {
            let mut jobs = self.jobs.lock().unwrap();
            let base = now_ms();
            for (i, f) in files.into_iter().enumerate() {
                let name = sanitize_filename(f.file_name.trim());
                let (category, default_dir) = self.resolve(&name);
                let dir = one_dir.clone().unwrap_or(default_dir);
                let taken: Vec<String> = jobs
                    .values()
                    .filter_map(|j| {
                        let r = j.rec.lock().unwrap();
                        (r.status != Status::Completed && same_dir(Path::new(&r.save_dir), &dir))
                            .then(|| r.file_name.clone())
                    })
                    .collect();
                let page = f.page.filter(|p| !p.trim().is_empty());
                let rec = DownloadRecord {
                    id: uuid::Uuid::new_v4().to_string(),
                    url: f.url.trim().to_string(),
                    headers: match &page {
                        Some(p) => super::grab::with_referer(&headers, p),
                        None => headers.clone(),
                    },
                    file_name: unique_name(&dir, &name, &taken),
                    save_dir: dir.to_string_lossy().to_string(),
                    total_size: f.total_size,
                    resumable: f.resumable,
                    segments: Vec::new(),
                    status: if start { Status::Queued } else { Status::Paused },
                    error: None,
                    category,
                    // the queue runs oldest first: keep the order of the list
                    created_at: base + i as u64,
                    completed_at: None,
                    expected_hash: None,
                    hash_ok: None,
                    resume: false,
                    speed_limit_kbps: 0,
                    auth_host: None,
                    stream: None,
                    page,
                };
                let job = Job::new(rec.clone());
                jobs.insert(rec.id.clone(), job.clone());
                made.push(job);
            }
        }
        self.changed();
        self.save_records();
        if start {
            self.pump();
        }
        made.iter().map(|j| view_of(j)).collect()
    }

    pub fn start(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let job = self.job(id)?;
        {
            let mut r = job.rec.lock().unwrap();
            if matches!(r.status, Status::Paused | Status::Error) {
                r.status = Status::Queued;
                r.error = None;
            } else if r.status == Status::Waiting {
                job.wake.notify_one(); // try again now
            }
        }
        self.changed();
        self.pump();
        Ok(())
    }

    pub fn pause(&self, id: &str) -> Result<(), String> {
        let job = self.job(id)?;
        pause_job(&job);
        self.changed();
        self.save_records();
        Ok(())
    }

    pub fn start_all(self: &Arc<Self>) {
        for job in self.all_jobs() {
            let mut r = job.rec.lock().unwrap();
            if matches!(r.status, Status::Paused | Status::Error) {
                r.status = Status::Queued;
                r.error = None;
            } else if r.status == Status::Waiting {
                job.wake.notify_one();
            }
        }
        self.changed();
        self.pump();
    }

    /// Start the downloads that came back queued (see `resume_on_start`).
    /// Call once the host is ready to show them.
    pub fn start_resumed(self: &Arc<Self>) {
        self.changed();
        self.pump();
    }

    /// The app is closing: remember what was running, and stop it.
    pub fn shutdown(&self) {
        for job in self.all_jobs() {
            let mut r = job.rec.lock().unwrap();
            if r.status.is_active() || matches!(r.status, Status::Queued | Status::Waiting) {
                r.resume = true;
            }
        }
        self.pause_all();
    }

    pub fn pause_all(&self) {
        for job in self.all_jobs() {
            pause_job(&job);
        }
        self.changed();
        self.save_records();
    }

    pub fn remove(self: &Arc<Self>, id: &str, delete_file: bool) -> Result<(), String> {
        let job = self
            .jobs
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| "Download not found".to_string())?;
        if let Some(t) = job.cancel.lock().unwrap().as_ref() {
            t.cancel();
        }
        if let Some(c) = self.checks.lock().unwrap().remove(id) {
            c.cancel.store(true, Ordering::Relaxed);
        }
        self.changed();
        self.save_records();

        // Files can only be deleted once the workers have released them.
        tauri::async_runtime::spawn(async move {
            for _ in 0..100 {
                if job.cancel.lock().unwrap().is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let (part, fin, completed, parts) = {
                let r = job.rec.lock().unwrap();
                (r.part_path(), r.final_path(), r.status == Status::Completed, r.parts_dir())
            };
            let _ = std::fs::remove_file(part);
            let _ = std::fs::remove_dir_all(parts);
            if delete_file && completed {
                let _ = std::fs::remove_file(fin);
            }
        });
        Ok(())
    }

    /// Throw away progress and download again from byte 0.
    pub fn restart(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let job = self.job(id)?;
        {
            let mut r = job.rec.lock().unwrap();
            if r.status.is_active() || job.cancel.lock().unwrap().is_some() {
                return Err("Stop the download first".into());
            }
            let _ = std::fs::remove_file(r.part_path());
            let _ = std::fs::remove_dir_all(r.parts_dir());
            if let Some(t) = r.stream.as_mut() {
                t.done.clear();
                t.parts = 0;
            }
            if r.status == Status::Completed {
                // Keep the finished file; the new copy gets its own name.
                let dir = PathBuf::from(&r.save_dir);
                r.file_name = unique_name(&dir, &r.file_name.clone(), &[]);
            }
            r.segments.clear();
            r.status = Status::Queued;
            r.error = None;
            r.completed_at = None;
            r.hash_ok = None;
        }
        self.checks.lock().unwrap().remove(id);
        self.changed();
        self.save_records();
        self.pump();
        Ok(())
    }

    /// Remove every finished download from the list (files stay on disk).
    pub fn remove_completed(&self) -> usize {
        let removed = {
            let mut jobs = self.jobs.lock().unwrap();
            let before = jobs.len();
            jobs.retain(|_, j| j.rec.lock().unwrap().status != Status::Completed);
            before - jobs.len()
        };
        self.changed();
        self.save_records();
        removed
    }

    /// Replace an expired link with a fresh one and keep the progress
    /// ("Change address" in the UI).
    pub async fn update_url(&self, id: &str, url: String) -> Result<(), String> {
        let job = self.job(id)?;
        let (headers, total, active) = {
            let r = job.rec.lock().unwrap();
            (r.headers.clone(), r.total_size, r.status.is_active() || r.status == Status::Waiting)
        };
        if active {
            return Err("Stop the download before changing its address".into());
        }
        let (p, auth_host) = self.probe_login(&url, &headers, None).await?;
        if total.is_some() && p.total_size != total {
            return Err(format!(
                "The new link points to a different file (size {} instead of {})",
                p.total_size.map(|s| s.to_string()).unwrap_or("unknown".into()),
                total.unwrap_or(0)
            ));
        }
        {
            let mut r = job.rec.lock().unwrap();
            r.url = url.trim().to_string();
            r.auth_host = auth_host;
            r.resumable = p.resumable;
            if r.status == Status::Error {
                r.status = Status::Paused;
                r.error = None;
            }
        }
        self.changed();
        self.save_records();
        Ok(())
    }

    pub fn paths(&self, id: &str) -> Result<(PathBuf, PathBuf, bool), String> {
        let job = self.job(id)?;
        let r = job.rec.lock().unwrap();
        Ok((r.final_path(), PathBuf::from(&r.save_dir), r.status == Status::Completed))
    }

    pub fn update_settings(self: &Arc<Self>, mut new: Settings) -> Result<Settings, String> {
        clamp_settings(&mut new);
        if new.download_dir.trim().is_empty() {
            return Err("Download folder cannot be empty".into());
        }
        check_categories(&mut new)?;
        for t in [&new.schedule.start_time, &new.schedule.stop_time] {
            if parse_hm(t).is_none() {
                return Err(format!("Invalid time \"{t}\", use HH:MM"));
            }
        }
        // The proxy: its password goes to the encrypted store, never into the settings.
        let typed_password = std::mem::take(&mut new.proxy.password);
        if new.proxy.mode == "manual" {
            let known = if typed_password.is_empty() {
                self.creds.get(PROXY_KEY).map(|l| l.password).unwrap_or_default()
            } else {
                typed_password.clone()
            };
            net::client(&new.proxy, &known, USER_AGENT, Duration::from_secs(20))?;
        }
        for r in &new.bandwidth.rules {
            for t in [&r.start, &r.end] {
                if parse_hm(t).is_none() {
                    return Err(format!("Invalid time \"{t}\" in the speed schedule, use HH:MM"));
                }
            }
            if !r.days.iter().any(|d| *d) {
                return Err("Every time range of the speed schedule needs at least one day".into());
            }
        }
        let had_password = !typed_password.is_empty();
        if had_password {
            self.creds.set(PROXY_KEY, &Login { user: new.proxy.username.clone(), password: typed_password })?;
        } else if new.proxy.username.trim().is_empty() {
            self.creds.remove(PROXY_KEY);
        }
        new.proxy.password_set = self.creds.has(PROXY_KEY);
        let proxy_changed = had_password || {
            let old = self.settings.lock().unwrap();
            serde_json::to_value(&old.proxy).ok() != serde_json::to_value(&new.proxy).ok()
        };
        *self.settings.lock().unwrap() = new.clone();
        store::save(&self.settings_path, &new).map_err(|e| e.to_string())?;
        if proxy_changed {
            match build_client(&new, &self.creds) {
                Ok(c) => *self.client.lock().unwrap() = c,
                Err(e) => eprintln!("proxy: {e}"),
            }
        }
        self.apply_limit();
        self.pump();
        Ok(new)
    }

    /// A download the server refused for lack of a login: take the one typed in
    /// the prompt and start it again.
    pub fn set_download_login(self: &Arc<Self>, id: &str, login: &LoginInput) -> Result<(), String> {
        let job = self.job(id)?;
        let url = job.rec.lock().unwrap().url.clone();
        let key = host_key(&url).ok_or("This address has no server to log in to")?;
        self.keep_login(&key, login)?;
        job.rec.lock().unwrap().auth_host = Some(key);
        self.start(id)
    }

    /// The global limit that applies right now, in KiB/s (0 = unlimited): the
    /// bandwidth schedule's range for this time of day, else the speed limit
    /// setting.
    pub fn effective_speed_limit_kbps(&self) -> u64 {
        let offset = self.clock_offset_min.load(Ordering::Relaxed);
        effective_limit(&self.settings.lock().unwrap(), offset)
    }

    /// Tests move the clock the speed schedule reads.
    #[doc(hidden)]
    pub fn set_clock_offset_minutes(&self, minutes: i64) {
        self.clock_offset_min.store(minutes, Ordering::Relaxed);
    }

    /// Hand the limit in force to the limiter, and to the torrents when it changed.
    fn apply_limit(&self) {
        let kbps = self.effective_speed_limit_kbps();
        self.limiter.set_rate(kbps * 1024);
        if self.applied_limit.swap(kbps, Ordering::Relaxed) != kbps {
            self.events.speed_limit_changed(kbps);
        }
    }

    /// Give one download its own limit (KiB/s, 0 = none). It works together
    /// with the global limit: the tighter one wins.
    pub fn set_download_limit(&self, id: &str, kbps: u64) -> Result<(), String> {
        let job = self.job(id)?;
        let kbps = kbps.min(100_000_000);
        job.rec.lock().unwrap().speed_limit_kbps = kbps;
        job.limiter.set_rate(kbps * 1024);
        self.changed();
        self.save_records();
        Ok(())
    }

    // ---------- when everything finishes ----------

    /// Is anything downloading, waiting for a slot or waiting for the network?
    /// Torrents count through the host; a seeding one does not.
    fn busy(&self) -> bool {
        let http = self.all_jobs().iter().any(|j| {
            let s = j.rec.lock().unwrap().status;
            s.is_active() || matches!(s, Status::Queued | Status::Waiting)
        });
        http || self.events.others_busy()
    }

    /// Choose what happens once everything has finished: none | exit | sleep |
    /// shutdown. It happens once, then goes back to none (and it is not saved,
    /// so a restart clears it). If nothing is running yet, it waits for the
    /// first download to start and fires when the last one ends.
    pub fn set_finish_action(&self, action: &str) -> Result<(), String> {
        if !["none", "exit", "sleep", "shutdown"].contains(&action) {
            return Err(format!("Unknown action \"{action}\""));
        }
        let busy = self.busy();
        {
            let mut f = self.finish.lock().unwrap();
            f.action = action.to_string();
            f.seen_busy = busy;
            f.idle_checks = 0;
        }
        self.events.finish_action_changed(action);
        Ok(())
    }

    pub fn finish_action(&self) -> String {
        self.finish.lock().unwrap().action.clone()
    }

    /// Called about once a second.
    fn check_finish(&self) {
        if self.finish.lock().unwrap().action == "none" {
            return;
        }
        let busy = self.busy();
        let due = {
            let mut f = self.finish.lock().unwrap();
            if f.action == "none" {
                return;
            }
            if busy {
                f.seen_busy = true;
                f.idle_checks = 0;
                None
            } else if f.seen_busy {
                f.idle_checks += 1;
                if f.idle_checks >= 2 {
                    f.seen_busy = false;
                    f.idle_checks = 0;
                    Some(std::mem::replace(&mut f.action, "none".into()))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(action) = due {
            self.events.finish_action_changed("none");
            self.events.finish_action(&action);
        }
    }

    // ---------- checksums ----------

    /// Calculate SHA-256, SHA-1 and MD5 of a finished download in the
    /// background. Progress goes out through `EngineEvents::checksum`.
    pub fn start_checksum(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let job = self.job(id)?;
        let (path, done) = {
            let r = job.rec.lock().unwrap();
            (r.final_path(), r.status == Status::Completed)
        };
        if !done {
            return Err("The download is not finished yet".into());
        }
        if !path.is_file() {
            return Err("The file is not on disk any more".into());
        }
        let check = Arc::new(CheckJob {
            cancel: AtomicBool::new(false),
            state: Mutex::new(ChecksumState { id: id.to_string(), running: true, ..Default::default() }),
        });
        {
            let mut checks = self.checks.lock().unwrap();
            if checks.get(id).is_some_and(|c| c.state.lock().unwrap().running) {
                return Ok(()); // already on its way
            }
            checks.insert(id.to_string(), check.clone());
        }
        let mgr = self.clone();
        let id = id.to_string();
        tauri::async_runtime::spawn_blocking(move || {
            let mut last = Instant::now() - Duration::from_secs(1);
            let res = checksum::compute(&path, None, &check.cancel, |done, total| {
                let mut st = check.state.lock().unwrap();
                st.done = done;
                st.total = total;
                if last.elapsed() >= Duration::from_millis(150) {
                    last = Instant::now();
                    let snap = st.clone();
                    drop(st);
                    mgr.events.checksum(&id, &snap);
                }
            });
            let snap = {
                let mut st = check.state.lock().unwrap();
                st.running = false;
                match res {
                    Ok(h) => {
                        st.done = st.total;
                        st.result = Some(h);
                    }
                    Err(e) => st.error = Some(e),
                }
                st.clone()
            };
            if let Some(h) = &snap.result {
                mgr.settle_expected(&id, h);
            }
            mgr.events.checksum(&id, &snap);
        });
        Ok(())
    }

    pub fn cancel_checksum(&self, id: &str) {
        if let Some(c) = self.checks.lock().unwrap().get(id) {
            c.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Where a checksum calculation stands (also the last result, until the
    /// download is removed or restarted).
    pub fn checksum_state(&self, id: &str) -> ChecksumState {
        match self.checks.lock().unwrap().get(id) {
            Some(c) => c.state.lock().unwrap().clone(),
            None => ChecksumState { id: id.to_string(), ..Default::default() },
        }
    }

    /// A full calculation finished: if a checksum was expected, it gets its verdict.
    fn settle_expected(&self, id: &str, h: &Hashes) {
        let Ok(job) = self.job(id) else { return };
        let verdict = {
            let r = job.rec.lock().unwrap();
            r.expected_hash.as_deref().and_then(checksum::parse_expected).map(|(a, hex)| h.get(a) == hex)
        };
        if verdict.is_some() {
            job.rec.lock().unwrap().hash_ok = verdict;
            self.changed();
            self.save_records();
        }
    }

    /// A download just finished: verify the checksum that was expected, off the
    /// worker threads, and warn when it does not match.
    fn verify_expected(self: &Arc<Self>, job: &Arc<Job>) {
        let (expected, path) = {
            let r = job.rec.lock().unwrap();
            (r.expected_hash.clone(), r.final_path())
        };
        let Some((algo, want)) = expected.as_deref().and_then(checksum::parse_expected) else { return };
        job.hash_checking.store(true, Ordering::Relaxed);
        self.changed();
        let (mgr, job) = (self.clone(), job.clone());
        tauri::async_runtime::spawn_blocking(move || {
            let res = checksum::compute(&path, Some(algo), &AtomicBool::new(false), |_, _| {});
            job.hash_checking.store(false, Ordering::Relaxed);
            match res {
                Ok(h) => {
                    let ok = h.get(algo) == want;
                    job.rec.lock().unwrap().hash_ok = Some(ok);
                    mgr.changed();
                    mgr.save_records();
                    if !ok {
                        mgr.events.hash_mismatch(&view_of(&job));
                    }
                }
                Err(_) => mgr.changed(),
            }
        });
    }

    // ---------- scheduling ----------

    /// Start queued downloads while there are free slots.
    pub(crate) fn pump(self: &Arc<Self>) {
        let max = self.settings.lock().unwrap().max_active as usize;
        let to_start: Vec<Arc<Job>> = {
            let jobs = self.jobs.lock().unwrap();
            let mut active = 0usize;
            let mut queued: Vec<(u64, Arc<Job>)> = Vec::new();
            for j in jobs.values() {
                let r = j.rec.lock().unwrap();
                // A download waiting for the connection keeps its place.
                if r.status.is_active() || r.status == Status::Waiting {
                    active += 1;
                } else if r.status == Status::Queued {
                    queued.push((r.created_at, j.clone()));
                }
            }
            queued.sort_by_key(|(t, _)| *t);
            let mut picked = Vec::new();
            for (_, j) in queued {
                if active >= max {
                    break;
                }
                j.rec.lock().unwrap().status = Status::Connecting;
                active += 1;
                picked.push(j);
            }
            picked
        };
        if !to_start.is_empty() {
            // something started, even if it ends before the next check sees it
            self.finish.lock().unwrap().seen_busy = true;
        }
        for job in to_start {
            let mgr = self.clone();
            tauri::async_runtime::spawn(async move { mgr.run(job).await });
        }
    }

    async fn run(self: Arc<Self>, job: Arc<Job>) {
        let token = CancellationToken::new();
        *job.cancel.lock().unwrap() = Some(token.clone());
        // Paused between being picked by pump() and getting here.
        if job.rec.lock().unwrap().status != Status::Connecting {
            *job.cancel.lock().unwrap() = None;
            self.changed();
            return;
        }
        self.changed();

        let connections = self.settings.lock().unwrap().connections as usize;
        let (first_wait, longest_wait) = *self.reconnect.lock().unwrap();
        let mut wait = first_wait;
        let mut progress_at_last_drop: Option<u64> = None;
        let result = loop {
            let res = worker::execute(&self, &job, &token, connections).await;
            let Err(err) = res else { break Ok(()) };
            if token.is_cancelled() || !err.transient || !self.settings.lock().unwrap().auto_reconnect {
                break Err(err);
            }
            // The connection dropped (or the server is busy): wait, then go on
            // from where it stopped. Without progress between two drops the
            // waits get longer; with progress they start over.
            let now = job.rec.lock().unwrap().downloaded();
            if progress_at_last_drop.is_some_and(|p| now > p) {
                wait = first_wait;
            }
            progress_at_last_drop = Some(now);
            job.conns.store(0, Ordering::SeqCst);
            for s in job.rec.lock().unwrap().segments.iter_mut() {
                s.claimed = false;
            }
            match self.wait_for_connection(&job, &token, &err.msg, &mut wait, longest_wait).await {
                Ok(()) => continue,
                Err(e) => break Err(e),
            }
        };

        let outcome = {
            let mut r = job.rec.lock().unwrap();
            for s in r.segments.iter_mut() {
                s.claimed = false;
            }
            match result {
                Ok(()) => Some(true), // worker::execute marked it completed
                Err(_) if token.is_cancelled() => {
                    r.status = Status::Paused;
                    r.error = None;
                    None
                }
                Err(e) => {
                    r.status = Status::Error;
                    r.error = Some(e.msg);
                    Some(false)
                }
            }
        };
        job.conns.store(0, Ordering::SeqCst);
        *job.cancel.lock().unwrap() = None;
        self.changed();
        self.save_records();

        // Removed from the list meanwhile: stay quiet.
        let still_listed = self.jobs.lock().unwrap().contains_key(&job.rec.lock().unwrap().id);
        if still_listed {
            match outcome {
                Some(true) => {
                    self.events.finished(&view_of(&job));
                    self.verify_expected(&job);
                }
                Some(false) => self.events.failed(&view_of(&job)),
                None => {}
            }
        }
        self.pump();
    }

    /// The download lost its connection. Show "waiting", then ask the server
    /// for its first byte now and then (waits grow up to `longest`, a "try now"
    /// from the person skips the wait) until it answers. Returns Ok when it is
    /// time to carry on, Err for something that waiting will not fix (a 404, a
    /// refused login) or when it was stopped.
    async fn wait_for_connection(
        &self,
        job: &Arc<Job>,
        token: &CancellationToken,
        reason: &str,
        wait: &mut Duration,
        longest: Duration,
    ) -> Result<(), RunError> {
        let (url, headers, auth_host) = {
            let mut r = job.rec.lock().unwrap();
            r.status = Status::Waiting;
            r.error = Some(format!("Connection lost ({reason}). DownLite keeps trying and carries on when it is back"));
            (r.url.clone(), r.headers.clone(), r.auth_host.clone())
        };
        self.changed();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(*wait) => {}
                _ = job.wake.notified() => {}
                _ = token.cancelled() => return Err(RunError { msg: "Cancelled".into(), transient: false }),
            }
            let client = self.client();
            let login = auth_host.as_deref().and_then(|k| self.login_for(k));
            let tried = tokio::select! {
                r = probe_typed(&client, &url, &headers, login.as_ref()) => r,
                _ = token.cancelled() => return Err(RunError { msg: "Cancelled".into(), transient: false }),
            };
            match tried {
                Ok(_) => {
                    {
                        let mut r = job.rec.lock().unwrap();
                        r.status = Status::Connecting;
                        r.error = None;
                    }
                    self.changed();
                    return Ok(());
                }
                Err(e) if e.is_transient() => {
                    *wait = (*wait * 2).min(longest);
                    if let ProbeError::Network(m) | ProbeError::Invalid(m) = &e {
                        job.rec.lock().unwrap().error = Some(format!("Connection lost ({m}). DownLite keeps trying and carries on when it is back"));
                    }
                }
                Err(e) => return Err(RunError { msg: e.to_string(), transient: false }),
            }
        }
    }

    pub(crate) fn retry_unit_ms(&self) -> u64 {
        self.retry_unit_ms.load(Ordering::Relaxed)
    }

    /// Tests shorten the pause between retries of a failed request.
    #[doc(hidden)]
    pub fn set_retry_unit_ms(&self, ms: u64) {
        self.retry_unit_ms.store(ms.max(1), Ordering::Relaxed);
    }

    /// Wait times for the connection to come back (first, longest). Tests
    /// shorten them.
    #[doc(hidden)]
    pub fn set_reconnect_timing(&self, first: Duration, longest: Duration) {
        *self.reconnect.lock().unwrap() = (first, longest);
    }

    /// Called every tick: fire the scheduled start / stop and detect the end
    /// of a scheduled run.
    fn check_schedule(self: &Arc<Self>) {
        let sched = self.settings.lock().unwrap().schedule.clone();
        let now = Local::now();
        let day_ok = sched.days[now.weekday().num_days_from_monday() as usize];
        let hm = now.format("%H:%M").to_string();
        let stamp = format!("{} {hm}", now.format("%Y-%m-%d"));

        let mut st = self.scheduler.lock().unwrap();
        if sched.enabled && day_ok && Some(hm.as_str()) == normalize_hm(&sched.start_time).as_deref()
            && st.last_start != stamp
        {
            st.last_start = stamp.clone();
            st.running = true;
            drop(st);
            self.start_all();
            return;
        }
        if sched.enabled && sched.stop_enabled && day_ok
            && Some(hm.as_str()) == normalize_hm(&sched.stop_time).as_deref()
            && st.last_stop != stamp
        {
            st.last_stop = stamp;
            st.running = false;
            drop(st);
            self.pause_all();
            return;
        }
        if st.running {
            let busy = self.all_jobs().iter().any(|j| {
                let s = j.rec.lock().unwrap().status;
                s.is_active() || matches!(s, Status::Queued | Status::Waiting)
            });
            if !busy {
                st.running = false;
                drop(st);
                self.events.schedule_done(&sched.on_complete);
            }
        }
    }

    // ---------- plumbing ----------

    pub(crate) fn changed(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }

    pub fn save_records(&self) {
        let recs: Vec<DownloadRecord> = {
            let jobs = self.jobs.lock().unwrap();
            let mut v: Vec<DownloadRecord> =
                jobs.values().map(|j| j.rec.lock().unwrap().clone()).collect();
            v.sort_by_key(|r| r.created_at);
            v
        };
        if let Err(e) = store::save(&self.records_path, &recs) {
            eprintln!("failed to save downloads: {e}");
        }
    }

    fn job(&self, id: &str) -> Result<Arc<Job>, String> {
        self.jobs
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| "Download not found".to_string())
    }

    fn all_jobs(&self) -> Vec<Arc<Job>> {
        self.jobs.lock().unwrap().values().cloned().collect()
    }

    fn spawn_ticker(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tauri::async_runtime::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(500));
            let mut tick: u64 = 0;
            loop {
                interval.tick().await;
                let Some(m) = weak.upgrade() else { break };
                tick += 1;
                let any_active = m.update_speeds();
                if m.dirty.swap(false, Ordering::SeqCst) || any_active {
                    m.events.updated(m.list());
                }
                if any_active && tick % 4 == 0 {
                    m.save_records();
                }
                if tick % 4 == 0 {
                    m.check_schedule();
                }
                if tick % 2 == 0 {
                    m.check_finish();
                    m.apply_limit(); // a time range of the schedule may have begun or ended
                }
            }
        });
    }

    fn update_speeds(&self) -> bool {
        let now = Instant::now();
        let mut any = false;
        for job in self.all_jobs() {
            let (bytes, active) = {
                let r = job.rec.lock().unwrap();
                let bytes = if job.live.load(Ordering::Relaxed) { job.live_bytes.load(Ordering::Relaxed) } else { r.downloaded() };
                (bytes, r.status.is_active())
            };
            let mut sp = job.speed.lock().unwrap();
            let dt = now.duration_since(sp.last_at).as_secs_f64();
            if active && dt > 0.0 {
                any = true;
                let inst = bytes.saturating_sub(sp.last_bytes) as f64 / dt;
                sp.value = if sp.value == 0.0 { inst } else { 0.3 * inst + 0.7 * sp.value };
            } else if !active {
                sp.value = 0.0;
            }
            sp.last_bytes = bytes;
            sp.last_at = now;
        }
        any
    }
}

fn pause_job(job: &Job) {
    let token = job.cancel.lock().unwrap().clone();
    match token {
        Some(t) => t.cancel(), // run() switches it to Paused when the workers stop
        None => {
            let mut r = job.rec.lock().unwrap();
            if r.status == Status::Queued || r.status == Status::Connecting {
                r.status = Status::Paused;
            }
        }
    }
}

fn view_of(job: &Job) -> DownloadView {
    let speed = job.speed.lock().unwrap().value.max(0.0) as u64;
    let stopping = job.cancel.lock().unwrap().as_ref().is_some_and(|t| t.is_cancelled());
    let r = job.rec.lock().unwrap();
    let downloaded = r.downloaded();
    let eta = match (r.total_size, speed) {
        (Some(t), s) if s > 0 && r.status.is_active() => Some(t.saturating_sub(downloaded) / s),
        _ => None,
    };
    let mut segments: Vec<SegmentView> = r
        .segments
        .iter()
        .map(|s| SegmentView { start: s.start, end: s.end, downloaded: s.downloaded.min(s.len()) })
        .collect();
    segments.sort_by_key(|s| s.start);
    DownloadView {
        id: r.id.clone(),
        url: r.url.clone(),
        file_name: r.file_name.clone(),
        save_dir: r.save_dir.clone(),
        total_size: r.total_size,
        downloaded,
        resumable: r.resumable,
        status: r.status,
        stopping: stopping && r.status.is_active(),
        error: r.error.clone(),
        category: r.category.clone(),
        created_at: r.created_at,
        completed_at: r.completed_at,
        speed: if r.status.is_active() { speed } else { 0 },
        eta,
        connections: job.conns.load(Ordering::SeqCst),
        segments,
        expected_hash: r.expected_hash.clone(),
        hash_ok: r.hash_ok,
        hash_checking: job.hash_checking.load(Ordering::Relaxed),
        speed_limit_kbps: r.speed_limit_kbps,
        stream: r.stream.as_ref().map(|s| s.kind.clone()),
        role: r.stream.as_ref().filter(|s| !s.role.is_empty()).map(|s| s.role.clone()),
        note: r.stream.as_ref().and_then(|s| s.note.clone()),
    }
}

/// The global limit for the time it is now, from the settings alone.
fn effective_limit(s: &Settings, offset_min: i64) -> u64 {
    let now = Local::now() + chrono::Duration::minutes(offset_min);
    let minute = chrono::Timelike::hour(&now) * 60 + chrono::Timelike::minute(&now);
    s.bandwidth.limit_at(now.weekday().num_days_from_monday() as usize, minute).unwrap_or(s.speed_limit_kbps)
}

/// The HTTP client for these settings.
fn build_client(s: &Settings, creds: &CredStore) -> Result<Client, String> {
    let password = creds.get(PROXY_KEY).map(|l| l.password).unwrap_or_default();
    net::download_client(&s.proxy, &password, USER_AGENT, Duration::from_secs(20))
}

fn clamp_settings(s: &mut Settings) {
    if !PROXY_MODES.contains(&s.proxy.mode.as_str()) {
        s.proxy.mode = "system".into();
    }
    if !PROXY_KINDS.contains(&s.proxy.kind.as_str()) {
        s.proxy.kind = "http".into();
    }
    s.proxy.host = s.proxy.host.trim().to_string();
    s.proxy.username = s.proxy.username.trim().to_string();
    s.connections = s.connections.clamp(1, 32);
    s.max_active = s.max_active.clamp(1, 20);
    if !THEMES.contains(&s.theme.as_str()) {
        s.theme = "system".into();
    }
    if !ACCENTS.contains(&s.accent.as_str()) {
        s.accent = "amber".into();
    }
    s.seed_ratio = if s.seed_ratio.is_finite() { s.seed_ratio.clamp(0.0, 1000.0) } else { 0.0 };
    if !["none", "exit", "sleep", "shutdown"].contains(&s.schedule.on_complete.as_str()) {
        s.schedule.on_complete = "none".into();
    }
}

/// Tidy the category list in place, or say what is wrong with it: names are
/// trimmed and unique, extensions lower case and used by one category only
/// (the first one that lists it), folders usable.
fn check_categories(s: &mut Settings) -> Result<(), String> {
    check_folder(&s.general_folder)?;
    check_folder(&s.torrent_folder)?;
    s.general_folder = s.general_folder.trim().to_string();
    s.torrent_folder = s.torrent_folder.trim().to_string();
    let mut seen_names: Vec<String> = vec![GENERAL.to_lowercase(), super::model::TORRENTS.to_lowercase()];
    let mut seen_exts: std::collections::HashSet<String> = std::collections::HashSet::new();
    for c in s.categories.iter_mut() {
        c.name = c.name.trim().to_string();
        if c.name.is_empty() {
            return Err("Every category needs a name".into());
        }
        if c.name.chars().count() > 40 || c.name.chars().any(char::is_control) {
            return Err(format!("\"{}\" is not a usable category name", c.name));
        }
        let key = c.name.to_lowercase();
        if seen_names.contains(&key) {
            return Err(format!("There is more than one category called \"{}\"", c.name));
        }
        seen_names.push(key);
        check_folder(&c.folder)?;
        c.folder = c.folder.trim().to_string();
        let mut exts: Vec<String> = Vec::new();
        for e in c.extensions.iter().filter_map(|e| normalize_ext(e)) {
            if seen_exts.insert(e.clone()) {
                exts.push(e);
            }
        }
        c.extensions = exts;
        if !CATEGORY_ICONS.contains(&c.icon.as_str()) {
            c.icon = "tag".into();
        }
    }
    Ok(())
}

fn parse_hm(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

/// "2:5" -> "02:05"
fn normalize_hm(s: &str) -> Option<String> {
    parse_hm(s).map(|(h, m)| format!("{h:02}:{m:02}"))
}

/// hls | dash when the content type or the name says the address is a stream manifest.
fn stream_kind(content_type: Option<&str>, file_name: &str, url: &str) -> Option<String> {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let path = reqwest::Url::parse(url).map(|u| u.path().to_ascii_lowercase()).unwrap_or_default();
    let name = file_name.to_ascii_lowercase();
    if ct.contains("mpegurl") || name.ends_with(".m3u8") || path.ends_with(".m3u8") {
        Some("hls".into())
    } else if ct.contains("dash+xml") || name.ends_with(".mpd") || path.ends_with(".mpd") {
        Some("dash".into())
    } else {
        None
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase()
        == b.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase()
}
