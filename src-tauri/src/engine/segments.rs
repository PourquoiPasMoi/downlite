//! Downloads a stream (HLS or DASH) in parts. The parts are fetched by several
//! connections at once through the same client, speed limits and retry rules
//! as every other download, kept as small files in `<name>.parts`, and joined
//! into one file at the end. Pausing keeps the finished parts; a part that was
//! in flight starts again.
//!
//! The progress the window shows keeps the shape it has for a file: the parts
//! are grouped into a few blocks that play the role of segments, so the file
//! map and the flow chart work as they always did. Sizes are estimates until
//! the parts are in (the average of what has arrived so far).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aes::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};
use futures_util::StreamExt;
use reqwest::header::RANGE;
use reqwest::StatusCode;
use tokio::io::AsyncWriteExt;
use tokio::sync::OnceCell;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::dash::{Rep, Source};
use super::hls::{self, Media};
use super::manager::{DownloadManager, Job};
use super::model::{Segment, Status};
use super::probe::{describe, with_headers};
use super::resolve;
use super::worker::{finalize_file, RunError};

const MAX_RETRIES: u32 = 5;
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(20);
/// Blocks the parts are grouped into for the file map and the flow chart.
const MAX_BLOCKS: usize = 24;

#[derive(Debug, Clone)]
pub struct PlanPart {
    pub url: String,
    pub range: Option<(u64, u64)>,
    pub key: Option<usize>,
    pub iv: [u8; 16],
}

/// Everything needed to fetch a stream: the init section, the parts in order, the keys.
#[derive(Debug, Clone)]
pub struct Plan {
    pub init: Option<PlanPart>,
    pub parts: Vec<PlanPart>,
    pub durations: Vec<f64>,
    pub keys: Vec<String>,
    pub ext: &'static str,
}

impl Plan {
    pub fn from_media(m: &Media, audio_only: bool) -> Plan {
        let part = |url: &str, range, key: Option<usize>, seq| PlanPart {
            url: url.to_string(),
            range,
            key,
            iv: key.map(|k| hls::iv_for(&m.keys[k], seq)).unwrap_or([0; 16]),
        };
        Plan {
            init: m.init.as_ref().map(|i| part(&i.url, i.range, i.key, i.seq)),
            parts: m.segments.iter().map(|s| part(&s.url, s.range, s.key, s.seq)).collect(),
            durations: m.segments.iter().map(|s| s.duration).collect(),
            keys: m.keys.iter().map(|k| k.uri.clone()).collect(),
            ext: hls::extension_of(m, audio_only),
        }
    }

    /// None for a representation that is one plain file.
    pub fn from_dash(rep: &Rep) -> Option<Plan> {
        let Source::Segments { init, parts } = &rep.source else { return None };
        let part = |url: &str, range| PlanPart { url: url.to_string(), range, key: None, iv: [0; 16] };
        Some(Plan {
            init: init.as_ref().map(|(u, r)| part(u, *r)),
            parts: parts.iter().map(|(u, r, _)| part(u, *r)).collect(),
            durations: parts.iter().map(|(_, _, d)| *d).collect(),
            keys: Vec::new(),
            ext: resolve::plan_ext(rep),
        })
    }
}

enum FetchError {
    Cancelled,
    Retry(String),
    Fatal(String),
}

impl From<FetchError> for RunError {
    fn from(e: FetchError) -> Self {
        match e {
            FetchError::Cancelled => RunError::permanent("Cancelled"),
            FetchError::Retry(m) => RunError::transient(m),
            FetchError::Fatal(m) => RunError::permanent(m),
        }
    }
}

fn status_error(status: StatusCode) -> FetchError {
    if status == StatusCode::UNAUTHORIZED {
        return FetchError::Fatal("Login required: the server wants a user name and password (press Log in)".into());
    }
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::REQUEST_TIMEOUT {
        return FetchError::Retry(format!("Server responded with {status}"));
    }
    if status == StatusCode::FORBIDDEN || status == StatusCode::GONE || status == StatusCode::NOT_FOUND {
        return FetchError::Fatal(format!(
            "Server responded with {status}. The links of this video may have expired: open the video page again and send it again"
        ));
    }
    FetchError::Fatal(format!("Server responded with {status}"))
}

struct Run {
    mgr: Arc<DownloadManager>,
    job: Arc<Job>,
    token: CancellationToken,
    headers: Vec<(String, String)>,
    auth_host: Option<String>,
    plan: Plan,
    dir: PathBuf,
    /// 1 if the init section is item 0, else 0. Items are the init section and the parts.
    off: usize,
    /// 0 free, 1 taken by a connection, 2 on disk
    state: Mutex<Vec<u8>>,
    size: Vec<AtomicU64>,
    got: Vec<AtomicU64>,
    keys: Vec<OnceCell<[u8; 16]>>,
}

impl Run {
    fn items(&self) -> usize {
        self.plan.parts.len() + self.off
    }
    fn item(&self, k: usize) -> &PlanPart {
        if k < self.off { self.plan.init.as_ref().unwrap() } else { &self.plan.parts[k - self.off] }
    }
    fn seconds(&self, k: usize) -> f64 {
        if k < self.off { 0.0 } else { self.plan.durations[k - self.off] }
    }
    fn file(&self, k: usize) -> PathBuf {
        self.dir.join(format!("{k:06}"))
    }

    fn request(&self, url: &str) -> reqwest::RequestBuilder {
        let req = with_headers(self.mgr.client().get(url), &self.headers);
        match self.auth_host.as_deref().and_then(|k| self.mgr.login_for(k)) {
            Some(l) => req.basic_auth(l.user, Some(l.password)),
            None => req,
        }
    }

    fn claim(&self) -> Option<usize> {
        let mut st = self.state.lock().unwrap();
        let k = st.iter().position(|s| *s == 0)?;
        st[k] = 1;
        Some(k)
    }

    async fn key(&self, idx: usize) -> Result<[u8; 16], FetchError> {
        self.keys[idx]
            .get_or_try_init(|| async {
                let bytes = self.get_bytes(&self.plan.keys[idx], None, None).await?;
                <[u8; 16]>::try_from(bytes.as_slice())
                    .map_err(|_| FetchError::Fatal(format!("The decryption key has {} bytes instead of 16", bytes.len())))
            })
            .await
            .copied()
    }

    /// One GET into memory. `counter` is where the bytes received so far are reported.
    async fn get_bytes(
        &self,
        url: &str,
        range: Option<(u64, u64)>,
        counter: Option<&AtomicU64>,
    ) -> Result<Vec<u8>, FetchError> {
        let mut req = self.request(url);
        if let Some((off, len)) = range {
            req = req.header(RANGE, format!("bytes={}-{}", off, off + len.max(1) - 1));
        }
        let resp = tokio::select! {
            r = tokio::time::timeout(RESPONSE_TIMEOUT, req.send()) => match r {
                Ok(r) => r.map_err(|e| FetchError::Retry(describe(&e)))?,
                Err(_) => return Err(FetchError::Retry("The server did not answer".into())),
            },
            _ = self.token.cancelled() => return Err(FetchError::Cancelled),
        };
        let status = resp.status();
        if !status.is_success() {
            return Err(status_error(status));
        }
        // 200 to a range request: the server sent the whole file, cut the part out of it
        let whole = range.is_some() && status != StatusCode::PARTIAL_CONTENT;
        let mut stream = resp.bytes_stream();
        let mut data: Vec<u8> = Vec::new();
        loop {
            let next = tokio::select! {
                n = tokio::time::timeout(READ_TIMEOUT, stream.next()) => n,
                _ = self.token.cancelled() => return Err(FetchError::Cancelled),
            };
            let chunk = match next {
                Err(_) => return Err(FetchError::Retry("Connection timed out".into())),
                Ok(None) => break,
                Ok(Some(Err(e))) => return Err(FetchError::Retry(describe(&e))),
                Ok(Some(Ok(c))) => c,
            };
            self.mgr.limiter.acquire(chunk.len()).await;
            self.job.limiter.acquire(chunk.len()).await;
            data.extend_from_slice(&chunk);
            if let Some(c) = counter {
                c.store(data.len() as u64, Ordering::Relaxed);
            }
        }
        if whole {
            let (off, len) = range.unwrap();
            let (a, b) = (off as usize, (off + len) as usize);
            if data.len() < b {
                return Err(FetchError::Retry("Connection closed early".into()));
            }
            data = data[a..b].to_vec();
        } else if let Some((_, len)) = range {
            if (data.len() as u64) < len {
                return Err(FetchError::Retry("Connection closed early".into()));
            }
        }
        Ok(data)
    }

    async fn fetch_once(&self, k: usize) -> Result<Vec<u8>, FetchError> {
        let part = self.item(k);
        let mut data = self.get_bytes(&part.url, part.range, Some(&self.got[k])).await?;
        if let Some(key) = part.key {
            let key = self.key(key).await?;
            let plain = cbc::Decryptor::<aes::Aes128>::new(&key.into(), &part.iv.into())
                .decrypt_padded::<Pkcs7>(&mut data)
                .map_err(|_| FetchError::Fatal("A part could not be decrypted (is the key right?)".into()))?
                .len();
            data.truncate(plain);
        }
        Ok(data)
    }

    async fn fetch(&self, k: usize) -> Result<Vec<u8>, FetchError> {
        let mut attempts = 0u32;
        loop {
            self.got[k].store(0, Ordering::Relaxed);
            match self.fetch_once(k).await {
                Ok(d) => return Ok(d),
                Err(FetchError::Retry(msg)) => {
                    attempts += 1;
                    if attempts > MAX_RETRIES {
                        return Err(FetchError::Retry(msg));
                    }
                    let delay = Duration::from_millis(self.mgr.retry_unit_ms() << (attempts - 1).min(4));
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = self.token.cancelled() => return Err(FetchError::Cancelled),
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn write(&self, k: usize, data: &[u8]) -> Result<(), FetchError> {
        let tmp = self.dir.join(format!("{k:06}.tmp"));
        let io = |e: std::io::Error| FetchError::Fatal(format!("Disk write failed: {e}"));
        let mut f = tokio::fs::File::create(&tmp).await.map_err(io)?;
        f.write_all(data).await.map_err(io)?;
        f.flush().await.map_err(io)?;
        drop(f);
        tokio::fs::rename(&tmp, self.file(k)).await.map_err(io)
    }

    fn mark_done(&self, k: usize, len: u64) {
        self.size[k].store(len.max(1), Ordering::Relaxed);
        self.got[k].store(0, Ordering::Relaxed);
        self.state.lock().unwrap()[k] = 2;
        if k >= self.off {
            if let Some(t) = self.job.rec.lock().unwrap().stream.as_mut() {
                t.set_done(k - self.off, true);
            }
        }
        self.mgr.changed();
    }

    fn release(&self, k: usize) {
        self.got[k].store(0, Ordering::Relaxed);
        self.state.lock().unwrap()[k] = 0;
    }
}

async fn worker(run: Arc<Run>) -> Result<(), FetchError> {
    loop {
        if run.token.is_cancelled() {
            return Err(FetchError::Cancelled);
        }
        let Some(k) = run.claim() else { return Ok(()) };
        run.job.conns.fetch_add(1, Ordering::SeqCst);
        let res = async {
            let data = run.fetch(k).await?;
            run.write(k, &data).await?;
            Ok::<u64, FetchError>(data.len() as u64)
        }
        .await;
        run.job.conns.fetch_sub(1, Ordering::SeqCst);
        match res {
            Ok(len) => run.mark_done(k, len),
            Err(e) => {
                run.release(k);
                run.mgr.changed();
                return Err(e);
            }
        }
    }
}

// ------------------------------------------------------------------ progress

/// The blocks the parts are grouped into, and the sizes they were laid out with.
struct View {
    laid: bool,
    /// The sizes were laid out again once real part sizes were known.
    calibrated: bool,
    /// item ranges [a, b) per block
    ranges: Vec<(usize, usize)>,
    lens: Vec<u64>,
    total: u64,
    at: Instant,
}

impl Run {
    /// Estimated length of an item: its real size once it is in, else what its
    /// length of video usually weighs.
    fn estimate(&self, k: usize, rate: f64) -> u64 {
        let done = self.size[k].load(Ordering::Relaxed);
        if done > 0 {
            return done;
        }
        let got = self.got[k].load(Ordering::Relaxed);
        let guess = if k < self.off { 4096 } else { (rate * self.seconds(k)) as u64 };
        got.max(guess).max(1)
    }

    /// Bytes per second of video, learnt from the parts that are in; the
    /// playlist's own figure until the first one arrives.
    fn rate(&self, hint_bps: u64) -> f64 {
        let (mut bytes, mut secs) = (0u64, 0.0f64);
        for k in self.off..self.items() {
            let s = self.size[k].load(Ordering::Relaxed);
            if s > 0 {
                bytes += s;
                secs += self.seconds(k);
            }
        }
        if secs >= 1.0 && bytes > 0 {
            bytes as f64 / secs
        } else {
            hint_bps as f64 / 8.0
        }
    }

    fn refresh(&self, view: &mut View, hint_bps: u64, force: bool) {
        let n = self.items();
        // the sound of the part count: bytes that are on disk or on their way
        let live: u64 = (0..n).map(|k| self.size[k].load(Ordering::Relaxed) + self.got[k].load(Ordering::Relaxed)).sum();
        self.job.set_live_bytes(live);

        let rate = self.rate(hint_bps);
        let any_done = (0..n).any(|k| self.size[k].load(Ordering::Relaxed) > 0);
        if rate <= 0.0 && !any_done {
            return; // no idea of the size yet
        }
        let est_total: u64 = (0..n).map(|k| self.estimate(k, rate)).sum();
        let drift = if view.total > 0 { (est_total as f64 - view.total as f64).abs() / view.total as f64 } else { 0.0 };
        // the first real sizes correct the announced bit rate at once; after that, at most every 8 seconds
        let done_parts = (self.off..n).filter(|k| self.size[*k].load(Ordering::Relaxed) > 0).count();
        let enough = done_parts >= 3.min(self.plan.parts.len());
        let drifted = drift > 0.12 && (view.at.elapsed() > Duration::from_secs(8) || (!view.calibrated && enough));
        if !view.laid || force || drifted {
            if enough {
                view.calibrated = true;
            }
            let parts = self.plan.parts.len().max(1);
            let blocks = parts.min(MAX_BLOCKS);
            view.ranges = (0..blocks)
                .map(|j| {
                    let (a, b) = (j * parts / blocks, (j + 1) * parts / blocks);
                    (if j == 0 { 0 } else { a + self.off }, b + self.off)
                })
                .collect();
            view.lens = view.ranges.iter().map(|&(a, b)| (a..b).map(|k| self.estimate(k, rate)).sum::<u64>().max(1)).collect();
            view.total = view.lens.iter().sum();
            view.laid = true;
            view.at = Instant::now();
        }
        let mut segs = Vec::with_capacity(view.ranges.len());
        let mut start = 0u64;
        for (&(a, b), &len) in view.ranges.iter().zip(&view.lens) {
            let have: u64 = (a..b).map(|k| self.size[k].load(Ordering::Relaxed) + self.got[k].load(Ordering::Relaxed)).sum();
            segs.push(Segment { start, end: start + len, downloaded: have.min(len), claimed: false });
            start += len;
        }
        let mut r = self.job.rec.lock().unwrap();
        r.segments = segs;
        r.total_size = Some(view.total);
    }
}

async fn refresh_loop(run: Arc<Run>, hint_bps: u64, stop: Arc<AtomicBool>) {
    let mut view = View { laid: false, calibrated: false, ranges: Vec::new(), lens: Vec::new(), total: 0, at: Instant::now() };
    while !stop.load(Ordering::Relaxed) {
        run.refresh(&mut view, hint_bps, false);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    run.refresh(&mut view, hint_bps, true);
}

// ------------------------------------------------------------------- the run

fn join_parts(dir: &Path, items: usize, out: &Path) -> Result<u64, String> {
    use std::io::{BufWriter, Write};
    let file = std::fs::File::create(out).map_err(|e| format!("Cannot create file: {e}"))?;
    let mut w = BufWriter::with_capacity(1 << 20, file);
    let mut total = 0u64;
    for k in 0..items {
        let p = dir.join(format!("{k:06}"));
        let mut f = std::fs::File::open(&p).map_err(|e| format!("A downloaded part is missing: {e}"))?;
        total += std::io::copy(&mut f, &mut w).map_err(|e| format!("Not enough disk space or cannot write the file: {e}"))?;
        drop(f);
        let _ = std::fs::remove_file(&p);
    }
    w.flush().map_err(|e| format!("Cannot write the file: {e}"))?;
    let _ = std::fs::remove_dir(dir);
    Ok(total)
}

/// What happens to the parts once they are all in.
fn mux_parts(dir: &Path, items: usize, first: usize, out: &Path) -> Result<u64, String> {
    use super::mux::{mux, PartsReader};
    let parts = |a: usize, b: usize| PartsReader::new((a..b).map(|k| dir.join(format!("{k:06}"))).collect()).map_err(|e| format!("A downloaded part is missing: {e}"));
    let split = if first == 0 || first >= items { items } else { first };
    let mut inputs = vec![parts(0, split)?];
    if split < items {
        inputs.push(parts(split, items)?);
    }
    let file = std::fs::File::create(out).map_err(|e| format!("Cannot create file: {e}"))?;
    let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
    let total = mux(&mut inputs, &mut w).inspect_err(|_| {
        let _ = std::fs::remove_file(out);
    })?;
    drop(w);
    drop(inputs);
    let _ = std::fs::remove_dir_all(dir);
    Ok(total)
}

/// What happens to the parts once they are all in.
pub(crate) enum Finish {
    /// One after the other into one file (HLS, DASH).
    Join,
    /// The parts are one or two MP4 tracks, joined into a plain MP4. `first`
    /// parts belong to the first track; 0 when there is only one.
    Mux { first: usize },
}

pub(crate) async fn execute(
    mgr: &Arc<DownloadManager>,
    job: &Arc<Job>,
    token: &CancellationToken,
    connections: usize,
) -> Result<(), RunError> {
    let (url, headers, auth_host, task) = {
        let r = job.rec.lock().unwrap();
        (r.url.clone(), r.headers.clone(), r.auth_host.clone(), r.stream.clone().ok_or_else(|| RunError::permanent("Not a stream"))?)
    };
    let login = auth_host.as_deref().and_then(|k| mgr.login_for(k));
    let plan = tokio::select! {
        p = resolve::build_plan(mgr, &url, &headers, login.as_ref(), &task) => p?,
        _ = token.cancelled() => return Err(RunError::permanent("Cancelled")),
    };
    run_plan(mgr, job, token, connections, plan, headers, auth_host, task.bandwidth, Finish::Join).await
}

/// Download every part of `plan` that is not on disk yet, then finish the file.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_plan(
    mgr: &Arc<DownloadManager>,
    job: &Arc<Job>,
    token: &CancellationToken,
    connections: usize,
    plan: Plan,
    headers: Vec<(String, String)>,
    auth_host: Option<String>,
    hint_bps: u64,
    finish: Finish,
) -> Result<(), RunError> {
    let (task, part_path, dir, save_dir) = {
        let r = job.rec.lock().unwrap();
        (r.stream.clone().ok_or_else(|| RunError::permanent("Not a stream"))?, r.part_path(), r.parts_dir(), r.save_dir.clone())
    };
    tokio::fs::create_dir_all(&save_dir)
        .await
        .map_err(|e| RunError::permanent(format!("Cannot create folder {save_dir}: {e}")))?;
    let n = plan.parts.len();
    if n == 0 {
        return Err(RunError::permanent("The stream has no parts"));
    }
    let off = plan.init.is_some() as usize;

    // The saved parts only count when the stream is the one they came from.
    if task.parts as usize != n {
        let _ = std::fs::remove_dir_all(&dir);
        let mut r = job.rec.lock().unwrap();
        if let Some(t) = r.stream.as_mut() {
            t.done.clear();
            t.parts = n as u32;
        }
        r.segments.clear();
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| RunError::permanent(format!("Cannot create folder {}: {e}", dir.display())))?;

    let items = n + off;
    let run = Arc::new(Run {
        mgr: mgr.clone(),
        job: job.clone(),
        token: token.child_token(),
        headers,
        auth_host,
        keys: (0..plan.keys.len()).map(|_| OnceCell::new()).collect(),
        plan,
        dir: dir.clone(),
        off,
        state: Mutex::new(vec![0; items]),
        size: (0..items).map(|_| AtomicU64::new(0)).collect(),
        got: (0..items).map(|_| AtomicU64::new(0)).collect(),
    });
    // What is already on disk: a part counts when its file is there.
    {
        let mut st = run.state.lock().unwrap();
        let mut r = job.rec.lock().unwrap();
        for k in 0..items {
            let on_disk = std::fs::metadata(run.file(k)).map(|m| m.len()).unwrap_or(0);
            let listed = k < off || r.stream.as_ref().is_some_and(|t| t.is_done(k - off));
            if listed && on_disk > 0 {
                st[k] = 2;
                run.size[k].store(on_disk, Ordering::Relaxed);
            } else if k >= off {
                if let Some(t) = r.stream.as_mut() {
                    t.set_done(k - off, false);
                }
            }
        }
        if let Some(t) = r.stream.as_mut() {
            t.duration = run.plan.durations.iter().sum();
        }
        r.status = Status::Downloading;
        r.error = None;
    }
    mgr.changed();

    let stop = Arc::new(AtomicBool::new(false));
    job.live_on(true);
    let refresher = tokio::spawn(refresh_loop(run.clone(), hint_bps, stop.clone()));

    let mut set = JoinSet::new();
    for _ in 0..connections.clamp(1, 32).min(items) {
        set.spawn(worker(run.clone()));
    }
    let mut first_err: Option<FetchError> = None;
    while let Some(res) = set.join_next().await {
        let res = res.unwrap_or_else(|e| Err(FetchError::Fatal(format!("Worker crashed: {e}"))));
        if let Err(e) = res {
            if first_err.is_none() {
                first_err = Some(e);
                run.token.cancel();
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = refresher.await;
    if let Some(e) = first_err {
        job.live_on(false);
        return Err(e.into());
    }
    if run.state.lock().unwrap().iter().any(|s| *s != 2) {
        job.live_on(false);
        return Err(RunError::transient("The download is incomplete"));
    }

    // Join the parts into one file.
    job.conns.store(0, Ordering::SeqCst);
    let out = part_path.clone();
    let joined = tokio::task::spawn_blocking(move || match finish {
        Finish::Join => join_parts(&dir, items, &out),
        Finish::Mux { first } => mux_parts(&dir, items, first, &out),
    })
        .await
        .map_err(|e| RunError::permanent(e.to_string()))?
        .map_err(RunError::permanent)?;
    {
        let mut r = job.rec.lock().unwrap();
        r.total_size = Some(joined);
        for s in r.segments.iter_mut() {
            s.downloaded = s.len();
        }
    }
    job.live_on(false);
    finalize_file(mgr, job, &part_path).map_err(RunError::permanent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_from_a_media_playlist_gets_ivs_from_sequence_numbers() {
        let base = reqwest::Url::parse("https://h/p.m3u8").unwrap();
        let text = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:5\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:2,\na.ts\n#EXTINF:2,\nb.ts\n#EXT-X-ENDLIST\n";
        let hls::Playlist::Media(m) = hls::parse(text, &base).unwrap() else { panic!() };
        let p = Plan::from_media(&m, false);
        assert_eq!(p.parts.len(), 2);
        assert_eq!(p.ext, "ts");
        assert_eq!(p.parts[0].iv[15], 5);
        assert_eq!(p.parts[1].iv[15], 6);
        assert_eq!(p.keys, vec!["https://h/k".to_string()]);
    }
}
