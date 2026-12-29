//! The download engine: dynamic segmentation over parallel HTTP range
//! requests. When a connection finishes its segment it takes the largest
//! remaining piece of another segment and splits it in half, so every
//! connection stays busy until the end (dynamic segmentation).

use std::io::SeekFrom;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::{Response, StatusCode};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::manager::{DownloadManager, Job};
use super::model::{Segment, Status};
use super::probe::describe;
use super::util::{now_ms, parse_content_range};

/// Smallest segment created when a download starts.
const MIN_SEGMENT: u64 = 512 * 1024;
/// A running segment is only split if at least twice this much is left.
const MIN_SPLIT: u64 = 1024 * 1024;
const MAX_RETRIES: u32 = 5;
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Some servers accept a connection and never answer extra ones.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(20);
const WRITE_BUF: usize = 256 * 1024;

enum FetchError {
    Cancelled,
    Retry(String),
    Fatal(String),
}

/// Why a run ended. A transient one (the connection, a busy server) is worth
/// trying again once the network is back; a permanent one (404, 403, disk
/// full) is not.
pub(crate) struct RunError {
    pub msg: String,
    pub transient: bool,
}

impl RunError {
    pub(crate) fn permanent(msg: impl Into<String>) -> Self {
        Self { msg: msg.into(), transient: false }
    }
    pub(crate) fn transient(msg: impl Into<String>) -> Self {
        Self { msg: msg.into(), transient: true }
    }
}

impl From<FetchError> for RunError {
    fn from(e: FetchError) -> Self {
        let transient = matches!(e, FetchError::Retry(_));
        Self { msg: e.message(), transient }
    }
}

impl FetchError {
    fn message(self) -> String {
        match self {
            FetchError::Cancelled => "Cancelled".into(),
            FetchError::Retry(m) | FetchError::Fatal(m) => m,
        }
    }
}

struct Ctx {
    mgr: Arc<DownloadManager>,
    job: Arc<Job>,
    url: String,
    headers: Vec<(String, String)>,
    /// The server this download needs a login for, if any.
    auth_host: Option<String>,
    part: PathBuf,
    token: CancellationToken,
}

pub(crate) async fn execute(
    mgr: &Arc<DownloadManager>,
    job: &Arc<Job>,
    token: &CancellationToken,
    connections: usize,
) -> Result<(), RunError> {
    let kind = job.rec.lock().unwrap().stream.as_ref().map(|s| s.kind.clone());
    match kind.as_deref() {
        Some("hls") | Some("dash") => return super::segments::execute(mgr, job, token, connections).await,
        Some("youtube") => return super::tube::execute(mgr, job, token, connections).await,
        Some("ytdlp") => {
            return Err(RunError::permanent("This download was made with yt-dlp, which DownLite no longer uses. Add the video again: DownLite now saves it by itself"))
        }
        _ => {}
    }
    // found on a page: its address may have expired since
    tokio::select! {
        r = super::grab::refresh(mgr, job) => r?,
        _ = token.cancelled() => return Err(RunError::permanent("Cancelled")),
    }
    let (url, headers, part, save_dir, total, resumable, auth_host) = {
        let r = job.rec.lock().unwrap();
        let headers = match &r.page {
            Some(p) => super::grab::with_referer(&r.headers, p),
            None => r.headers.clone(),
        };
        (r.url.clone(), headers, r.part_path(), r.save_dir.clone(), r.total_size, r.resumable, r.auth_host.clone())
    };
    tokio::fs::create_dir_all(&save_dir)
        .await
        .map_err(|e| RunError::permanent(format!("Cannot create folder {save_dir}: {e}")))?;

    let ctx = Arc::new(Ctx {
        mgr: mgr.clone(),
        job: job.clone(),
        url,
        headers,
        auth_host,
        part,
        token: token.child_token(),
    });

    match total {
        Some(t) if resumable && t > 0 => {
            prepare_segments(&ctx, t, connections).await.map_err(RunError::permanent)?;
            set_status(&ctx, Status::Downloading);
            run_segmented(&ctx, connections).await?;
        }
        _ => {
            set_status(&ctx, Status::Downloading);
            run_single(&ctx, total).await?;
        }
    }
    finalize(&ctx).map_err(RunError::permanent)
}

fn set_status(ctx: &Ctx, status: Status) {
    ctx.job.rec.lock().unwrap().status = status;
    ctx.mgr.changed();
}

// ---------------------------------------------------------------- segmented

/// Reuse saved segments when the partial file matches, otherwise start over.
async fn prepare_segments(ctx: &Ctx, total: u64, connections: usize) -> Result<(), String> {
    let existing_len = tokio::fs::metadata(&ctx.part).await.map(|m| m.len()).ok();
    let reuse = {
        let r = ctx.job.rec.lock().unwrap();
        !r.segments.is_empty()
            && existing_len == Some(total)
            && r.segments.iter().map(|s| s.len()).sum::<u64>() == total
    };
    if reuse {
        return Ok(());
    }

    let part = ctx.part.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let file = std::fs::File::create(&part).map_err(|e| format!("Cannot create file: {e}"))?;
        // Without the sparse flag NTFS zero-fills everything before the first
        // write at a far offset, which blocks every connection but the first.
        make_sparse(&file);
        file.set_len(total)
            .map_err(|e| format!("Not enough disk space or cannot allocate file: {e}"))
    })
    .await
    .map_err(|e| e.to_string())??;

    let n = (connections.clamp(1, 32) as u64).min((total / MIN_SEGMENT).max(1));
    let size = total / n;
    let segments = (0..n)
        .map(|i| {
            let start = i * size;
            let end = if i == n - 1 { total } else { (i + 1) * size };
            Segment::new(start, end)
        })
        .collect();
    ctx.job.rec.lock().unwrap().segments = segments;
    Ok(())
}

async fn run_segmented(ctx: &Arc<Ctx>, connections: usize) -> Result<(), RunError> {
    let mut set = JoinSet::new();
    for _ in 0..connections.clamp(1, 32) {
        set.spawn(segment_worker(ctx.clone()));
    }

    let mut first_err: Option<FetchError> = None;
    while let Some(res) = set.join_next().await {
        let res = res.unwrap_or_else(|e| Err(FetchError::Fatal(format!("Worker crashed: {e}"))));
        if let Err(e) = res {
            if first_err.is_none() {
                first_err = Some(e);
                ctx.token.cancel();
            }
        }
    }
    if let Some(e) = first_err {
        return Err(e.into());
    }

    let left: u64 = ctx.job.rec.lock().unwrap().segments.iter().map(|s| s.remaining()).sum();
    if left > 0 {
        return Err(RunError { msg: format!("Download incomplete ({left} bytes missing)"), transient: true });
    }
    Ok(())
}

/// Pick work for a connection: an idle unfinished segment, or else split the
/// segment with the most bytes left.
fn claim(job: &Job) -> Option<usize> {
    let mut r = job.rec.lock().unwrap();
    let segs = &mut r.segments;
    if let Some(i) = segs.iter().position(|s| !s.claimed && s.remaining() > 0) {
        segs[i].claimed = true;
        return Some(i);
    }
    let (i, rem) = segs
        .iter()
        .enumerate()
        .map(|(i, s)| (i, s.remaining()))
        .max_by_key(|(_, rem)| *rem)?;
    if rem < 2 * MIN_SPLIT {
        return None;
    }
    let mid = segs[i].pos() + rem / 2;
    let old_end = segs[i].end;
    segs[i].end = mid; // the running worker sees the new end and stops there
    let mut fresh = Segment::new(mid, old_end);
    fresh.claimed = true;
    segs.push(fresh);
    Some(segs.len() - 1)
}

async fn segment_worker(ctx: Arc<Ctx>) -> Result<(), FetchError> {
    loop {
        let Some(idx) = claim(&ctx.job) else { return Ok(()) };
        ctx.job.conns.fetch_add(1, Ordering::SeqCst);
        let res = download_segment(&ctx, idx).await;
        let others = ctx.job.conns.fetch_sub(1, Ordering::SeqCst) - 1;
        ctx.job.rec.lock().unwrap().segments[idx].claimed = false;
        ctx.mgr.changed();
        match res {
            Ok(()) => {}
            // The server may refuse extra connections: drop this one and let
            // the remaining connections take over its segment.
            Err(FetchError::Retry(_)) if others > 0 => return Ok(()),
            Err(e) => return Err(e),
        }
    }
}

async fn download_segment(ctx: &Ctx, idx: usize) -> Result<(), FetchError> {
    let mut attempts = 0u32;
    loop {
        let (pos, end) = {
            let r = ctx.job.rec.lock().unwrap();
            (r.segments[idx].pos(), r.segments[idx].end)
        };
        if pos >= end {
            return Ok(());
        }
        match fetch_range(ctx, idx, pos, end).await {
            Ok(()) => attempts = 0,
            Err(FetchError::Retry(msg)) => {
                let now_pos = ctx.job.rec.lock().unwrap().segments[idx].pos();
                if now_pos > pos {
                    attempts = 0;
                }
                attempts += 1;
                if attempts > MAX_RETRIES {
                    return Err(FetchError::Retry(msg));
                }
                backoff(ctx, attempts).await?;
            }
            Err(e) => return Err(e),
        }
    }
}

async fn backoff(ctx: &Ctx, attempt: u32) -> Result<(), FetchError> {
    let delay = Duration::from_millis(ctx.mgr.retry_unit_ms() << (attempt - 1).min(4));
    tokio::select! {
        _ = tokio::time::sleep(delay) => Ok(()),
        _ = ctx.token.cancelled() => Err(FetchError::Cancelled),
    }
}

async fn fetch_range(ctx: &Ctx, idx: usize, pos: u64, end: u64) -> Result<(), FetchError> {
    let req = ctx.request().header(RANGE, format!("bytes={}-{}", pos, end - 1));
    let resp = send(ctx, req).await?;

    let status = resp.status();
    if status != StatusCode::PARTIAL_CONTENT {
        return Err(if status == StatusCode::OK {
            FetchError::Fatal("The server no longer accepts resuming (range requests)".into())
        } else {
            status_error(status)
        });
    }
    if let Some((start, _, _)) = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range)
    {
        if start != pos {
            return Err(FetchError::Fatal("The server returned the wrong byte range".into()));
        }
    }

    let mut file = OpenOptions::new()
        .write(true)
        .open(&ctx.part)
        .await
        .map_err(|e| FetchError::Fatal(format!("Cannot open file: {e}")))?;
    file.seek(SeekFrom::Start(pos))
        .await
        .map_err(|e| FetchError::Fatal(format!("Disk error: {e}")))?;

    let cur = stream_body(ctx, idx, resp, file, pos).await?;
    let end_now = ctx.job.rec.lock().unwrap().segments[idx].end;
    if cur < end_now {
        return Err(FetchError::Retry("Connection closed early".into()));
    }
    Ok(())
}

// ------------------------------------------------------------------- single

/// Servers without range support: one connection, restart from zero on error.
async fn run_single(ctx: &Ctx, total: Option<u64>) -> Result<(), RunError> {
    let mut attempts = 0u32;
    loop {
        {
            let mut r = ctx.job.rec.lock().unwrap();
            let mut seg = Segment::new(0, total.unwrap_or(u64::MAX));
            seg.claimed = true;
            r.segments = vec![seg];
        }
        let res = single_attempt(ctx, total).await;
        match res {
            Ok(()) => return Ok(()),
            Err(FetchError::Retry(msg)) => {
                attempts += 1;
                if attempts > 3 {
                    return Err(RunError { msg, transient: true });
                }
                backoff(ctx, attempts).await?;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

async fn single_attempt(ctx: &Ctx, total: Option<u64>) -> Result<(), FetchError> {
    let file = File::create(&ctx.part)
        .await
        .map_err(|e| FetchError::Fatal(format!("Cannot create file: {e}")))?;
    let resp = send(ctx, ctx.request()).await?;
    if !resp.status().is_success() {
        return Err(status_error(resp.status()));
    }
    ctx.job.conns.store(1, Ordering::SeqCst);
    let res = stream_body(ctx, 0, resp, file, 0).await;
    ctx.job.conns.store(0, Ordering::SeqCst);
    let cur = res?;

    let mut r = ctx.job.rec.lock().unwrap();
    match total {
        Some(t) if cur < t => Err(FetchError::Retry("Connection closed early".into())),
        Some(_) => Ok(()),
        None => {
            // Size was unknown: now we know it.
            r.total_size = Some(cur);
            r.segments[0].end = cur;
            Ok(())
        }
    }
}

// ------------------------------------------------------------------- shared

impl Ctx {
    fn request(&self) -> reqwest::RequestBuilder {
        let client = self.mgr.client();
        let req = match reqwest::Url::parse(&self.url) {
            Ok(u) => super::net::get(&client, &u),
            Err(_) => client.get(&self.url),
        };
        let req = super::probe::with_headers(req, &self.headers);
        // A server that wants a login gets it with every request.
        match self.auth_host.as_deref().and_then(|k| self.mgr.login_for(k)) {
            Some(l) => req.basic_auth(l.user, Some(l.password)),
            None => req,
        }
    }
}

async fn send(ctx: &Ctx, req: reqwest::RequestBuilder) -> Result<Response, FetchError> {
    tokio::select! {
        r = tokio::time::timeout(RESPONSE_TIMEOUT, req.send()) => match r {
            Ok(r) => r.map_err(|e| FetchError::Retry(describe(&e))),
            Err(_) => Err(FetchError::Retry("The server did not answer".into())),
        },
        _ = ctx.token.cancelled() => Err(FetchError::Cancelled),
    }
}

fn status_error(status: StatusCode) -> FetchError {
    if status == StatusCode::UNAUTHORIZED {
        return FetchError::Fatal("Login required: the server wants a user name and password (press Log in)".into());
    }
    let msg = format!("Server responded with {status}");
    if status.is_server_error()
        || status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::REQUEST_TIMEOUT
    {
        FetchError::Retry(msg)
    } else {
        FetchError::Fatal(msg)
    }
}

/// Copy the response body into the file from `pos`, stopping at the
/// segment's (possibly shrinking) end. Returns the position reached on disk.
async fn stream_body(
    ctx: &Ctx,
    idx: usize,
    resp: Response,
    mut file: File,
    pos: u64,
) -> Result<u64, FetchError> {
    let mut stream = resp.bytes_stream();
    let mut cur = pos;
    let mut buf: Vec<u8> = Vec::with_capacity(WRITE_BUF);

    let outcome: Result<(), FetchError> = loop {
        let next = tokio::select! {
            n = tokio::time::timeout(READ_TIMEOUT, stream.next()) => n,
            _ = ctx.token.cancelled() => break Err(FetchError::Cancelled),
        };
        let chunk = match next {
            Err(_) => break Err(FetchError::Retry("Connection timed out".into())),
            Ok(None) => break Ok(()),
            Ok(Some(Err(e))) => break Err(FetchError::Retry(describe(&e))),
            Ok(Some(Ok(c))) => c,
        };
        // The global limit and this download's own: the tighter one decides.
        ctx.mgr.limiter.acquire(chunk.len()).await;
        ctx.job.limiter.acquire(chunk.len()).await;

        let seg_end = ctx.job.rec.lock().unwrap().segments[idx].end;
        let buffered = cur + buf.len() as u64;
        if buffered >= seg_end {
            break Ok(());
        }
        let take = (chunk.len() as u64).min(seg_end - buffered) as usize;
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= WRITE_BUF {
            if let Err(e) = flush(ctx, idx, &mut file, &mut buf, &mut cur).await {
                break Err(e);
            }
        }
        if cur + buf.len() as u64 >= seg_end {
            break Ok(());
        }
    };

    // Always keep what was received, even when pausing.
    flush(ctx, idx, &mut file, &mut buf, &mut cur).await?;
    outcome.map(|_| cur)
}

async fn flush(
    ctx: &Ctx,
    idx: usize,
    file: &mut File,
    buf: &mut Vec<u8>,
    cur: &mut u64,
) -> Result<(), FetchError> {
    if buf.is_empty() {
        return Ok(());
    }
    file.write_all(buf)
        .await
        .map_err(|e| FetchError::Fatal(format!("Disk write failed: {e}")))?;
    // tokio's File completes writes in the background; wait for them.
    file.flush()
        .await
        .map_err(|e| FetchError::Fatal(format!("Disk write failed: {e}")))?;
    *cur += buf.len() as u64;
    buf.clear();
    {
        let mut r = ctx.job.rec.lock().unwrap();
        let s = &mut r.segments[idx];
        s.downloaded = (*cur - s.start).min(s.len());
    }
    ctx.mgr.changed();
    Ok(())
}

// ----------------------------------------------------------------- finalize

fn finalize(ctx: &Ctx) -> Result<(), String> {
    finalize_file(&ctx.mgr, &ctx.job, &ctx.part)
}

/// Move the finished `.part` file to its real name and mark the download complete.
pub(crate) fn finalize_file(mgr: &DownloadManager, job: &Job, part: &std::path::Path) -> Result<(), String> {
    let mut r = job.rec.lock().unwrap();
    let dir = PathBuf::from(&r.save_dir);
    let mut name = r.file_name.clone();
    let mut target = dir.join(&name);
    // Something else created the file meanwhile: pick "name (n).ext".
    if target.exists() {
        let p = std::path::Path::new(&r.file_name);
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let mut n = 1;
        while target.exists() {
            name = format!("{stem} ({n}){ext}");
            target = dir.join(&name);
            n += 1;
        }
    }
    std::fs::rename(part, &target).map_err(|e| format!("Cannot finish file: {e}"))?;
    r.file_name = name;
    if r.total_size.is_none() {
        r.total_size = Some(r.downloaded());
    }
    r.status = Status::Completed;
    r.error = None;
    r.completed_at = Some(now_ms());
    drop(r);
    mgr.changed();
    Ok(())
}

#[cfg(windows)]
fn make_sparse(file: &std::fs::File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let mut returned = 0u32;
    // Best effort: FAT32/exFAT do not support sparse files.
    unsafe {
        DeviceIoControl(
            file.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        );
    }
}

#[cfg(not(windows))]
fn make_sparse(_file: &std::fs::File) {}
