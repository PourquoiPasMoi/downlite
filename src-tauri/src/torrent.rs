//! BitTorrent downloads (magnet links and .torrent files), built on librqbit.
//!
//! The session starts on first use, so someone who never adds a torrent never
//! opens the listening sockets (and never sees the firewall prompt). Torrents
//! show up in the same list as normal downloads: ids start with `t:`, files
//! are reported as "segments" so the file map and flow chart work unchanged,
//! and connected peers are reported as connections.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerMode, ListenerOptions, ManagedTorrent,
    Session, SessionOptions, SessionPersistenceConfig, TorrentStatsState,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::OnceCell;

use crate::engine::util::now_ms;
use crate::engine::DownloadManager;

pub const PREFIX: &str = "t:";
const PENDING_PREFIX: &str = "tp:";
const CATEGORY: &str = "Torrents";

/// What we remember per torrent on top of librqbit's own state.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Meta {
    created_at: u64,
    completed_at: Option<u64>,
    /// Magnet link or .torrent address it was added from (empty for local files).
    source: String,
    /// Paused by us when it finished (seeding off); never resumed automatically.
    done_paused: bool,
    /// Resumed by hand after it finished: keep sharing it.
    share: bool,
}

/// A magnet link whose file list is still being fetched from peers.
struct Pending {
    name: String,
    source: String,
    created_at: u64,
    error: Option<String>,
    task: Option<tauri::async_runtime::JoinHandle<()>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileView {
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
    pub name: String,
}

/// Same shape as `DownloadView`, plus a few torrent-only fields.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentView {
    pub kind: &'static str,
    pub id: String,
    pub url: String,
    pub file_name: String,
    pub save_dir: String,
    pub total_size: Option<u64>,
    pub downloaded: u64,
    pub resumable: bool,
    pub status: &'static str,
    pub stopping: bool,
    pub error: Option<String>,
    pub category: &'static str,
    pub created_at: u64,
    pub completed_at: Option<u64>,
    pub speed: u64,
    pub eta: Option<u64>,
    pub connections: usize,
    pub segments: Vec<FileView>,
    pub upload_speed: u64,
    pub uploaded: u64,
    pub peers_seen: u32,
    /// Connected peers that already have the whole torrent.
    pub seeds: u32,
    pub seeding: bool,
}

/// One connected peer, for the peer list in the details panel.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerRow {
    pub addr: String,
    pub client: String,
    pub kind: String,
    pub down_speed: u64,
    pub up_speed: u64,
    pub downloaded: u64,
    pub uploaded: u64,
}

pub struct TorrentHub {
    app: AppHandle,
    data_dir: PathBuf,
    session: OnceCell<Arc<Session>>,
    meta: Mutex<HashMap<String, Meta>>,
    pending: Mutex<HashMap<String, Pending>>,
    /// Last byte counters per "hash addr", to turn them into speeds.
    peer_counters: Mutex<HashMap<String, (u64, u64, Instant, u64, u64)>>,
    /// The list as last sent to the window (JSON), so the ticker can skip
    /// sending the same idle list every second.
    last_sent: Mutex<Vec<u8>>,
}

impl TorrentHub {
    pub fn new(app: AppHandle, data_dir: PathBuf) -> Arc<Self> {
        let meta: HashMap<String, Meta> =
            crate::engine::store::load(&data_dir.join("torrents.json")).unwrap_or_default();
        let hub = Arc::new(Self {
            app,
            data_dir,
            session: OnceCell::new(),
            meta: Mutex::new(meta),
            pending: Mutex::new(HashMap::new()),
            peer_counters: Mutex::new(HashMap::new()),
            last_sent: Mutex::new(Vec::new()),
        });
        // Torrents from the last run: bring the session back up to restore them.
        if !hub.meta.lock().unwrap().is_empty() {
            let h = hub.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = h.session().await {
                    eprintln!("torrents: {e}");
                }
            });
        }
        hub.clone().spawn_ticker();
        hub
    }

    fn settings(&self) -> crate::engine::model::Settings {
        self.app.state::<Arc<DownloadManager>>().settings()
    }

    /// Where torrents are saved: Downloads\Torrents, or the download folder.
    pub fn save_dir(&self) -> PathBuf {
        let s = self.settings();
        let base = PathBuf::from(&s.download_dir);
        if s.categorize { base.join(CATEGORY) } else { base }
    }

    async fn session(&self) -> Result<Arc<Session>, String> {
        self.session
            .get_or_try_init(|| async {
                let out = self.save_dir();
                let _ = std::fs::create_dir_all(&out);
                // DHT state lives in our own folder (librqbit's default is a
                // shared rqbit folder, whose saved port another copy or another
                // rqbit app may already hold). If the port is taken anyway,
                // retry on a random port, and as a last resort without DHT:
                // trackers and local discovery still find peers.
                let dht_file = self.data_dir.join("torrent-session").join("dht.json");
                let attempts = [
                    Some(librqbit::DhtSessionConfig {
                        persistence: Some(librqbit::dht::DhtPersistenceConfig {
                            config_filename: Some(dht_file),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    Some(librqbit::DhtSessionConfig { persistence: None, ..Default::default() }),
                    None,
                ];
                let mut last_err = String::new();
                let mut started = None;
                for dht in attempts {
                    match Session::new_with_opts(out.clone(), self.session_options(dht)).await {
                        Ok(s) => {
                            started = Some(s);
                            break;
                        }
                        Err(e) => last_err = format!("{e:#}"),
                    }
                }
                let session = started.ok_or_else(|| format!("Could not start the torrent engine: {last_err}"))?;
                apply_limit(&session, self.settings().speed_limit_kbps);
                Ok::<_, String>(session)
            })
            .await
            .cloned()
    }

    fn session_options(&self, dht: Option<librqbit::DhtSessionConfig>) -> SessionOptions {
        SessionOptions {
            dht,
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(self.data_dir.join("torrent-session")),
            }),
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
                enable_upnp_port_forwarding: true,
                ..Default::default()
            }),
            client_name_and_version: Some(format!("DownLite {}", crate::updater::VERSION)),
            ..Default::default()
        }
    }

    fn save_meta(&self) {
        let meta = self.meta.lock().unwrap().clone();
        let _ = crate::engine::store::save(&self.data_dir.join("torrents.json"), &meta);
    }

    fn find(&self, session: &Session, hash: &str) -> Option<Arc<ManagedTorrent>> {
        all(session).into_iter().find(|t| t.info_hash().as_string() == hash)
    }

    // ---------- adding ----------

    /// Add a magnet link, an http(s) address of a .torrent file, or a local
    /// .torrent path. Magnet links appear at once as "Getting file list".
    pub async fn add_source(self: &Arc<Self>, source: String, start: bool) -> Result<String, String> {
        let source = source.trim().to_string();
        if source.starts_with("magnet:") {
            return Ok(self.add_pending(source, start));
        }
        if source.starts_with("http://") || source.starts_with("https://") {
            let bytes = self.fetch(&source).await?;
            return self.add_file(bytes, source, start).await;
        }
        let bytes = std::fs::read(&source).map_err(|e| format!("Cannot read {source}: {e}"))?;
        self.add_file(bytes, String::new(), start).await
    }

    pub async fn add_bytes(self: &Arc<Self>, bytes: Vec<u8>, start: bool) -> Result<String, String> {
        self.add_file(bytes, String::new(), start).await
    }

    async fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        let client = self.app.state::<Arc<DownloadManager>>().client.clone();
        let resp = client.get(url).send().await.map_err(|e| format!("Could not get the .torrent file: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Could not get the .torrent file: {}", resp.status()));
        }
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err("That is not a .torrent file".into());
        }
        Ok(bytes.to_vec())
    }

    /// A .torrent file: one file goes straight into the torrents folder,
    /// several files get a folder named after the torrent.
    async fn add_file(self: &Arc<Self>, bytes: Vec<u8>, source: String, start: bool) -> Result<String, String> {
        let meta = librqbit::torrent_from_bytes(&bytes).map_err(|_| "That is not a valid .torrent file".to_string())?;
        let info = &meta.info.data;
        let multi = info.files.as_ref().is_some_and(|f| f.len() > 1);
        let mut folder = self.save_dir();
        if multi {
            let name = info
                .name
                .as_ref()
                .map(|n| String::from_utf8_lossy(n.as_ref()).to_string())
                .map(|n| crate::engine::util::sanitize_filename(&n))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| meta.info_hash.as_string());
            folder = folder.join(name);
        }
        self.add(AddTorrent::from_bytes(bytes.clone()), source, start, Some(folder)).await
    }

    fn add_pending(self: &Arc<Self>, magnet: String, start: bool) -> String {
        let id = format!("{PENDING_PREFIX}{}", uuid::Uuid::new_v4());
        let name = magnet_name(&magnet).unwrap_or_else(|| "Magnet link".into());
        let hub = self.clone();
        let (tid, src) = (id.clone(), magnet.clone());
        let task = tauri::async_runtime::spawn(async move {
            // Folder left to the engine: it only learns whether there are
            // several files once peers send the file list.
            let res = hub.add(AddTorrent::from_url(src.clone()), src, start, None).await;
            let mut pending = hub.pending.lock().unwrap();
            match res {
                Ok(_) => {
                    pending.remove(&tid);
                }
                Err(e) => {
                    if let Some(p) = pending.get_mut(&tid) {
                        p.error = Some(e);
                        p.task = None;
                    }
                }
            }
        });
        self.pending.lock().unwrap().insert(
            id.clone(),
            Pending { name, source: magnet, created_at: now_ms(), error: None, task: Some(task) },
        );
        self.emit();
        id
    }

    async fn add(
        self: &Arc<Self>,
        add: AddTorrent<'_>,
        source: String,
        start: bool,
        folder: Option<PathBuf>,
    ) -> Result<String, String> {
        let session = self.session().await?;
        if let Some(f) = &folder {
            let _ = std::fs::create_dir_all(f);
        }
        let opts = AddTorrentOptions {
            paused: !start,
            output_folder: folder.map(|f| f.to_string_lossy().to_string()),
            overwrite: true, // lets an interrupted download pick up its existing pieces
            ..Default::default()
        };
        let resp = session
            .add_torrent(add, Some(opts))
            .await
            .map_err(|e| format!("Could not add the torrent: {e:#}"))?;
        let handle = match resp {
            AddTorrentResponse::Added(_, h) => h,
            AddTorrentResponse::AlreadyManaged(_, h) => {
                return Err(format!(
                    "\"{}\" is already in the list",
                    h.name().unwrap_or_else(|| "This torrent".into())
                ))
            }
            AddTorrentResponse::ListOnly(_) => return Err("Unexpected answer from the torrent engine".into()),
        };
        let hash = handle.info_hash().as_string();
        self.meta.lock().unwrap().insert(
            hash.clone(),
            Meta { created_at: now_ms(), source, ..Default::default() },
        );
        self.save_meta();
        self.emit();
        Ok(format!("{PREFIX}{hash}"))
    }

    // ---------- actions ----------

    pub async fn start(&self, id: &str) -> Result<(), String> {
        if id.starts_with(PENDING_PREFIX) {
            return Err("Still getting the file list from peers".into());
        }
        let session = self.session().await?;
        let t = self.handle(&session, id)?;
        let finished = t.stats().finished;
        if let Some(m) = self.meta.lock().unwrap().get_mut(&t.info_hash().as_string()) {
            m.done_paused = false;
            m.share = finished;
        }
        self.save_meta();
        if t.is_paused() {
            session.unpause(&t).await.map_err(|e| format!("{e:#}"))?;
        }
        self.emit();
        Ok(())
    }

    pub async fn pause(&self, id: &str) -> Result<(), String> {
        let session = self.session().await?;
        let t = self.handle(&session, id)?;
        if !t.is_paused() {
            session.pause(&t).await.map_err(|e| format!("{e:#}"))?;
        }
        self.emit();
        Ok(())
    }

    pub async fn remove(&self, id: &str, delete_files: bool) -> Result<(), String> {
        if id.starts_with(PENDING_PREFIX) {
            if let Some(p) = self.pending.lock().unwrap().remove(id) {
                if let Some(task) = p.task {
                    task.abort();
                }
            }
            self.emit();
            return Ok(());
        }
        let session = self.session().await?;
        let t = self.handle(&session, id)?;
        let hash = t.info_hash().as_string();
        session
            .delete(t.id().into(), delete_files)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.meta.lock().unwrap().remove(&hash);
        self.save_meta();
        self.emit();
        Ok(())
    }

    pub async fn start_all(&self) {
        if let Some(s) = self.session.get() {
            for t in all(s) {
                let done = self.meta.lock().unwrap().get(&t.info_hash().as_string()).is_some_and(|m| m.done_paused);
                if t.is_paused() && !done {
                    let _ = s.unpause(&t).await;
                }
            }
            self.emit();
        }
    }

    pub async fn pause_all(&self) {
        if let Some(s) = self.session.get() {
            for t in all(s) {
                if !t.is_paused() {
                    let _ = s.pause(&t).await;
                }
            }
            self.emit();
        }
    }

    /// Remove finished torrents from the list (files stay). Returns how many.
    pub async fn remove_completed(&self) -> usize {
        let Some(s) = self.session.get() else { return 0 };
        let done: Vec<Arc<ManagedTorrent>> = all(s).into_iter().filter(|t| t.stats().finished).collect();
        let mut n = 0;
        for t in done {
            let hash = t.info_hash().as_string();
            if s.delete(t.id().into(), false).await.is_ok() {
                self.meta.lock().unwrap().remove(&hash);
                n += 1;
            }
        }
        self.save_meta();
        self.emit();
        n
    }

    /// (file to open, folder to show, finished)
    pub fn paths(&self, id: &str) -> Result<(PathBuf, PathBuf, bool), String> {
        let s = self.session.get().ok_or("The torrent engine is not running")?;
        let t = self.handle(s, id)?;
        let folder = t.output_folder().to_path_buf();
        let finished = t.stats().finished;
        // A single-file torrent opens the file, a multi-file one its folder.
        let target = t
            .with_metadata(|m| match m.file_infos.as_slice() {
                [one] => folder.join(&one.relative_filename),
                _ => folder.clone(),
            })
            .unwrap_or_else(|_| folder.clone());
        Ok((target, folder, finished))
    }

    /// Connected peers with their current speeds (live torrents only).
    pub fn peers(&self, id: &str) -> Result<Vec<PeerRow>, String> {
        if id.starts_with(PENDING_PREFIX) {
            return Ok(Vec::new());
        }
        let s = self.session.get().ok_or("The torrent engine is not running")?;
        let t = self.handle(s, id)?;
        let hash = t.info_hash().as_string();
        let Some(live) = t.live() else { return Ok(Vec::new()) };
        let snap = live.per_peer_stats_snapshot(Default::default());
        let now = Instant::now();
        let mut prev = self.peer_counters.lock().unwrap();
        let mut rows: Vec<PeerRow> = snap
            .peers
            .into_iter()
            .map(|(addr, p)| {
                let (down, up) = (p.counters.fetched_bytes, p.counters.uploaded_bytes);
                let key = format!("{hash} {addr}");
                // Speeds are smoothed over the last couple of polls.
                let (down_speed, up_speed) = match prev.get(&key) {
                    Some(&(d0, u0, t0, ds, us)) => {
                        let secs = now.duration_since(t0).as_secs_f64().max(0.2);
                        let d = (down.saturating_sub(d0) as f64 / secs) as u64;
                        let u = (up.saturating_sub(u0) as f64 / secs) as u64;
                        ((d + ds) / 2, (u + us) / 2)
                    }
                    None => (0, 0),
                };
                prev.insert(key, (down, up, now, down_speed, up_speed));
                let kind = serde_json::to_value(p.conn_kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_uppercase))
                    .unwrap_or_default();
                PeerRow {
                    addr,
                    client: p.client_name.unwrap_or_default(),
                    kind,
                    down_speed,
                    up_speed,
                    downloaded: down,
                    uploaded: up,
                }
            })
            .collect();
        // forget peers of this torrent that went away
        let alive: std::collections::HashSet<String> = rows.iter().map(|r| format!("{hash} {}", r.addr)).collect();
        prev.retain(|k, _| !k.starts_with(&hash) || alive.contains(k));
        rows.sort_by(|a, b| (b.down_speed + b.up_speed).cmp(&(a.down_speed + a.up_speed)).then(b.downloaded.cmp(&a.downloaded)));
        Ok(rows)
    }

    /// Drop every connection and ask the trackers, DHT and local network for
    /// peers again (a stop and start under the hood).
    pub async fn refresh_peers(&self, id: &str) -> Result<(), String> {
        let s = self.session().await?;
        let t = self.handle(&s, id)?;
        if t.is_paused() {
            return Err("Start the torrent first".into());
        }
        s.pause(&t).await.map_err(|e| format!("{e:#}"))?;
        s.unpause(&t).await.map_err(|e| format!("{e:#}"))?;
        self.emit();
        Ok(())
    }

    pub fn set_speed_limit(&self, kbps: u64) {
        if let Some(s) = self.session.get() {
            apply_limit(s, kbps);
        }
    }

    fn handle(&self, session: &Session, id: &str) -> Result<Arc<ManagedTorrent>, String> {
        let hash = id.strip_prefix(PREFIX).ok_or("Not a torrent")?;
        self.find(session, hash).ok_or_else(|| "This torrent is no longer in the list".to_string())
    }

    // ---------- views ----------

    pub fn list(&self) -> Vec<TorrentView> {
        let mut out: Vec<TorrentView> = Vec::new();
        if let Some(s) = self.session.get() {
            let meta = self.meta.lock().unwrap().clone();
            for t in all(s) {
                let hash = t.info_hash().as_string();
                let m = meta.get(&hash).cloned().unwrap_or_default();
                out.push(self.view(&t, &hash, &m));
            }
        }
        for (id, p) in self.pending.lock().unwrap().iter() {
            out.push(TorrentView {
                kind: "torrent",
                id: id.clone(),
                url: p.source.clone(),
                file_name: p.name.clone(),
                save_dir: self.save_dir().to_string_lossy().to_string(),
                total_size: None,
                downloaded: 0,
                resumable: true,
                status: if p.error.is_some() { "error" } else { "connecting" },
                stopping: false,
                error: p.error.clone(),
                category: CATEGORY,
                created_at: p.created_at,
                completed_at: None,
                speed: 0,
                eta: None,
                connections: 0,
                segments: Vec::new(),
                upload_speed: 0,
                uploaded: 0,
                peers_seen: 0,
                seeds: 0,
                seeding: false,
            });
        }
        out.sort_by_key(|v| v.created_at);
        out
    }

    fn view(&self, t: &ManagedTorrent, hash: &str, m: &Meta) -> TorrentView {
        let st = t.stats();
        let live = st.live.as_ref();
        let paused = t.is_paused();
        let status = match (&st.state, st.finished) {
            (TorrentStatsState::Error, _) => "error",
            (_, true) => "completed",
            (TorrentStatsState::Initializing { .. }, _) => "connecting",
            (TorrentStatsState::Paused, _) => "paused",
            (TorrentStatsState::Live, _) => "downloading",
        };
        let folder = t.output_folder().to_path_buf();
        let segments = t
            .with_metadata(|meta| {
                meta.file_infos
                    .iter()
                    .enumerate()
                    .map(|(i, f)| FileView {
                        start: f.offset_in_torrent,
                        end: f.offset_in_torrent + f.len,
                        downloaded: st.file_progress.get(i).copied().unwrap_or(0).min(f.len),
                        name: f.relative_filename.to_string_lossy().to_string(),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let source = if m.source.is_empty() {
            format!("magnet:?xt=urn:btih:{hash}")
        } else {
            m.source.clone()
        };
        let downloading = status == "downloading";
        let speed = if downloading { live.map(|l| l.download_speed.as_bytes()).unwrap_or(0) } else { 0 };
        let eta = (speed > 0).then(|| st.total_bytes.saturating_sub(st.progress_bytes) / speed);
        TorrentView {
            kind: "torrent",
            id: format!("{PREFIX}{hash}"),
            url: source,
            file_name: t.name().unwrap_or_else(|| hash.to_string()),
            save_dir: folder.to_string_lossy().to_string(),
            total_size: Some(st.total_bytes),
            downloaded: st.progress_bytes,
            resumable: true,
            status,
            stopping: false,
            error: st.error.clone(),
            category: CATEGORY,
            created_at: if m.created_at > 0 { m.created_at } else { now_ms() },
            completed_at: m.completed_at,
            speed,
            eta,
            connections: live.map(|l| l.snapshot.peer_stats.live as usize).unwrap_or(0),
            segments,
            upload_speed: if !paused { live.map(|l| l.upload_speed.as_bytes()).unwrap_or(0) } else { 0 },
            uploaded: st.uploaded_bytes,
            peers_seen: live.map(|l| l.snapshot.peer_stats.seen).unwrap_or(0),
            seeds: live.map(|l| l.snapshot.peer_stats.live_seeders).unwrap_or(0),
            seeding: st.finished && !paused,
        }
    }

    pub(crate) fn emit(&self) {
        let list = self.list();
        *self.last_sent.lock().unwrap() = serde_json::to_vec(&list).unwrap_or_default();
        let _ = self.app.emit("torrents:update", list);
    }

    /// Once a second: push the list to the window, stamp finished torrents,
    /// notify, and stop sharing finished ones unless seeding is on.
    fn spawn_ticker(self: Arc<Self>) {
        tauri::async_runtime::spawn(async move {
            let mut was_empty = true;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(s) = self.session.get().cloned() else {
                    if !self.pending.lock().unwrap().is_empty() || !was_empty {
                        was_empty = self.pending.lock().unwrap().is_empty();
                        self.emit();
                    }
                    continue;
                };
                let seed = self.settings().seed_torrents;
                let mut changed = false;
                for t in all(&s) {
                    let st = t.stats();
                    let hash = t.info_hash().as_string();
                    let (newly_done, stop_sharing) = {
                        let mut meta = self.meta.lock().unwrap();
                        let m = meta.entry(hash.clone()).or_insert_with(|| Meta { created_at: now_ms(), ..Default::default() });
                        let newly_done = st.finished && m.completed_at.is_none();
                        if newly_done {
                            m.completed_at = Some(now_ms());
                        }
                        let stop_sharing = st.finished && !seed && !t.is_paused() && !m.done_paused && !m.share;
                        if stop_sharing {
                            m.done_paused = true;
                        }
                        (newly_done, stop_sharing)
                    };
                    changed |= newly_done || stop_sharing;
                    if stop_sharing {
                        let _ = s.pause(&t).await;
                    }
                    if newly_done {
                        crate::notify(&self.app, "Torrent complete", &t.name().unwrap_or_default());
                    }
                }
                if changed {
                    self.save_meta();
                }
                let list = self.list();
                if !(list.is_empty() && was_empty) {
                    was_empty = list.is_empty();
                    // Nothing changed (all paused or finished): don't resend.
                    // Window hidden or minimised: skip, it catches up on focus.
                    let bytes = serde_json::to_vec(&list).unwrap_or_default();
                    let same = *self.last_sent.lock().unwrap() == bytes;
                    if !same {
                        if crate::ui_visible(&self.app) {
                            *self.last_sent.lock().unwrap() = bytes;
                            let _ = self.app.emit("torrents:update", list);
                        } else {
                            crate::mark_ui_behind();
                        }
                    }
                }
            }
        });
    }
}

fn all(s: &Session) -> Vec<Arc<ManagedTorrent>> {
    s.with_torrents(|it| it.map(|(_, t)| t.clone()).collect())
}

fn apply_limit(s: &Session, kbps: u64) {
    let bps = (kbps.saturating_mul(1024)).min(u32::MAX as u64) as u32;
    s.ratelimits.set_download_bps(std::num::NonZeroU32::new(bps));
}

/// The `dn=` (display name) of a magnet link.
fn magnet_name(magnet: &str) -> Option<String> {
    let url = reqwest::Url::parse(magnet).ok()?;
    url.query_pairs().find(|(k, _)| k == "dn").map(|(_, v)| v.to_string()).filter(|s| !s.is_empty())
}

/// Things the UI can hand us: a magnet link or a .torrent address/path.
pub fn is_torrent_source(s: &str) -> bool {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    lower.starts_with("magnet:?")
        || ((lower.starts_with("http://") || lower.starts_with("https://"))
            && lower.split(['?', '#']).next().is_some_and(|p| p.ends_with(".torrent")))
        || (Path::new(s).extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent")) && Path::new(s).is_file())
}

#[cfg(test)]
mod tests {
    use super::{is_torrent_source, magnet_name};

    #[test]
    fn sources() {
        assert!(is_torrent_source("magnet:?xt=urn:btih:abc"));
        assert!(is_torrent_source("https://example.com/ubuntu.iso.torrent?x=1"));
        assert!(!is_torrent_source("https://example.com/ubuntu.iso"));
        assert_eq!(magnet_name("magnet:?xt=urn:btih:abc&dn=Ubuntu%2024.04").as_deref(), Some("Ubuntu 24.04"));
    }
}
