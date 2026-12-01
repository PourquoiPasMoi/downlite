//! End-to-end engine test against a local HTTP server:
//! segmented download, pause/resume, and a server without range support.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use downlite_lib::engine::model::{DownloadView, Status};
use downlite_lib::engine::DownloadManager;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn test_data(len: usize) -> Arc<Vec<u8>> {
    let mut x: u32 = 12345;
    Arc::new((0..len).map(|_| { x = x.wrapping_mul(1103515245).wrapping_add(12345); (x >> 16) as u8 }).collect())
}

/// Minimal HTTP/1.1 server. `ranges=false` ignores Range headers.
async fn serve(data: Arc<Vec<u8>>, ranges: bool, bytes_per_sec: usize) -> String {
    serve_opts(data, ranges, bytes_per_sec, false).await
}

/// `slow_first_only`: throttle only requests starting at byte 0.
async fn serve_opts(data: Arc<Vec<u8>>, ranges: bool, bytes_per_sec: usize, slow_first_only: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let data = data.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut req = Vec::new();
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = match sock.read(&mut buf).await { Ok(0) | Err(_) => return, Ok(n) => n };
                    req.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&req).to_lowercase();
                let range = text.lines().find_map(|l| l.strip_prefix("range: bytes=")).map(str::to_string);
                let total = data.len();
                let (status, start, end, extra) = match (ranges, range) {
                    (true, Some(r)) => {
                        let (a, b) = r.trim().split_once('-').unwrap();
                        let a: usize = a.parse().unwrap();
                        let b: usize = if b.is_empty() { total - 1 } else { b.parse::<usize>().unwrap().min(total - 1) };
                        ("206 Partial Content", a, b + 1, format!("Content-Range: bytes {a}-{b}/{total}\r\nAccept-Ranges: bytes\r\n"))
                    }
                    _ => ("200 OK", 0, total, String::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\
                     Content-Disposition: attachment; filename=\"test file.bin\"\r\n{extra}Connection: close\r\n\r\n",
                    end - start
                );
                if sock.write_all(head.as_bytes()).await.is_err() { return; }
                let chunk = 32 * 1024;
                let mut pos = start;
                while pos < end {
                    let e = (pos + chunk).min(end);
                    if sock.write_all(&data[pos..e]).await.is_err() { return; }
                    pos = e;
                    if bytes_per_sec > 0 && (!slow_first_only || start == 0) {
                        tokio::time::sleep(Duration::from_secs_f64(chunk as f64 / bytes_per_sec as f64)).await;
                    }
                }
            });
        }
    });
    format!("http://{addr}/files/test%20file.bin")
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("downlite-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn find(mgr: &DownloadManager, id: &str) -> DownloadView {
    mgr.list().into_iter().find(|d| d.id == id).unwrap()
}

async fn wait_for(mgr: &DownloadManager, id: &str, secs: u64, cond: impl Fn(&DownloadView) -> bool) -> DownloadView {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let d = find(mgr, id);
        if cond(&d) { return d; }
        assert!(d.status != Status::Error, "download failed: {:?}", d.error);
        assert!(Instant::now() < deadline, "timed out, last state: {:?} {}/{:?}", d.status, d.downloaded, d.total_size);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn segmented_download_with_pause_and_resume() {
    let data = test_data(12 * 1024 * 1024);
    // 8 connections x 1 MB/s each -> roughly 1.5 s total
    let url = serve(data.clone(), true, 1024 * 1024).await;
    let dir = temp_dir("seg");
    let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));

    let d = mgr.add(url, None, None, true, vec![]).await.unwrap();
    assert_eq!(d.file_name, "test file.bin");
    assert!(d.resumable);
    assert_eq!(d.total_size, Some(data.len() as u64));

    let d1 = wait_for(&mgr, &d.id, 20, |d| d.downloaded > 2 * 1024 * 1024).await;
    println!("connections while running: {}", d1.connections);
    mgr.pause(&d.id).unwrap();
    let paused = wait_for(&mgr, &d.id, 10, |d| d.status == Status::Paused).await;
    assert!(paused.downloaded < data.len() as u64);
    assert!(dir.join("dl").join("test file.bin.part").exists());

    mgr.start(&d.id).unwrap();
    let done = wait_for(&mgr, &d.id, 60, |d| d.status == Status::Completed).await;
    println!("segments used: {}", done.segments.len());
    assert!(done.segments.len() >= 8, "expected dynamic splitting");

    let out = std::fs::read(dir.join("dl").join("test file.bin")).unwrap();
    assert_eq!(out.len(), data.len());
    assert!(out == *data, "file content mismatch");
    assert!(!dir.join("dl").join("test file.bin.part").exists());

    // Persistence: a fresh manager reloads the record.
    mgr.save_records();
    let again = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    assert_eq!(find(&again, &d.id).status, Status::Completed);

    // Same name again gets "(1)".
    let url2 = serve(data.clone(), true, 0).await;
    let d2 = mgr.add(url2, None, None, true, vec![]).await.unwrap();
    assert_eq!(d2.file_name, "test file (1).bin");
    wait_for(&mgr, &d2.id, 30, |d| d.status == Status::Completed).await;
    assert!(std::fs::read(dir.join("dl").join("test file (1).bin")).unwrap() == *data);
}

#[tokio::test(flavor = "multi_thread")]
async fn server_without_ranges() {
    let data = test_data(3 * 1024 * 1024 + 17);
    let url = serve(data.clone(), false, 0).await;
    let dir = temp_dir("single");
    let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    let d = mgr.add(url, Some("plain.bin".into()), None, true, vec![]).await.unwrap();
    assert!(!d.resumable);
    let done = wait_for(&mgr, &d.id, 30, |d| d.status == Status::Completed).await;
    assert_eq!(done.segments.len(), 1);
    assert!(std::fs::read(dir.join("dl").join("plain.bin")).unwrap() == *data);
}

#[tokio::test(flavor = "multi_thread")]
async fn dynamic_segmentation_splits_slow_segment() {
    let data = test_data(40 * 1024 * 1024);
    // Only the connection that starts at byte 0 is slow (1 MB/s).
    let url = serve_opts(data.clone(), true, 1024 * 1024, true).await;
    let dir = temp_dir("split");
    let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    let started = Instant::now();
    let d = mgr.add(url, Some("big.bin".into()), None, true, vec![]).await.unwrap();
    let done = wait_for(&mgr, &d.id, 30, |d| d.status == Status::Completed).await;
    println!("split test: {} segments, {:.1}s", done.segments.len(), started.elapsed().as_secs_f64());
    assert!(done.segments.len() > 8, "slow segment was never split");
    // Without splitting the first 5 MB segment alone would take ~5 s.
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(std::fs::read(dir.join("dl").join("big.bin")).unwrap() == *data);
}

/// Records what the engine reports besides the list, so a test can wait for it.
#[derive(Default)]
struct Spy {
    mismatches: std::sync::Mutex<Vec<String>>,
    done_actions: std::sync::Mutex<Vec<String>>,
    /// Pretend a torrent is still downloading.
    others: std::sync::atomic::AtomicBool,
    limits: std::sync::Mutex<Vec<u64>>,
}

struct SpyEvents(Arc<Spy>);

impl downlite_lib::engine::manager::EngineEvents for SpyEvents {
    fn updated(&self, _list: Vec<DownloadView>) {}
    fn hash_mismatch(&self, d: &DownloadView) {
        self.0.mismatches.lock().unwrap().push(d.file_name.clone());
    }
    fn others_busy(&self) -> bool {
        self.0.others.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn finish_action(&self, action: &str) {
        self.0.done_actions.lock().unwrap().push(action.to_string());
    }
    fn speed_limit_changed(&self, kbps: u64) {
        self.0.limits.lock().unwrap().push(kbps);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn checksums_manual_and_expected() {
    use downlite_lib::engine::checksum::{compute, parse_expected};
    use downlite_lib::engine::manager::AddOptions;
    use std::sync::atomic::AtomicBool;

    let data = test_data(3 * 1024 * 1024 + 5);
    let url = serve(data.clone(), true, 0).await;
    let dir = temp_dir("sum");
    let spy = Arc::new(Spy::default());
    let mgr = DownloadManager::new(Box::new(SpyEvents(spy.clone())), dir.join("data"), dir.join("dl"));

    // What the right answer is, computed from the bytes the server holds.
    let reference = dir.join("ref.bin");
    std::fs::write(&reference, &*data).unwrap();
    let want = compute(&reference, None, &AtomicBool::new(false), |_, _| {}).unwrap();

    // A malformed expected value is refused before anything is added.
    let bad = mgr
        .add_with(url.clone(), None, None, true, vec![], AddOptions { expected_hash: Some("12345".into()) })
        .await;
    assert!(bad.is_err());
    assert!(mgr.list().is_empty());

    // Right checksum (spaced and upper case, as people paste them): verified on completion.
    let spaced = want.sha256.to_uppercase().as_bytes().chunks(8).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(" ");
    let d = mgr
        .add_with(url.clone(), Some("good.bin".into()), None, true, vec![], AddOptions { expected_hash: Some(spaced) })
        .await
        .unwrap();
    let done = wait_for(&mgr, &d.id, 30, |d| d.status == Status::Completed && d.hash_ok.is_some()).await;
    assert_eq!(done.hash_ok, Some(true));
    assert!(spy.mismatches.lock().unwrap().is_empty());

    // Wrong checksum: flagged, and the host is told.
    let wrong = "0".repeat(64);
    let d2 = mgr
        .add_with(url.clone(), Some("bad.bin".into()), None, true, vec![], AddOptions { expected_hash: Some(wrong) })
        .await
        .unwrap();
    let done2 = wait_for(&mgr, &d2.id, 30, |d| d.status == Status::Completed && d.hash_ok.is_some()).await;
    assert_eq!(done2.hash_ok, Some(false));
    assert_eq!(spy.mismatches.lock().unwrap().as_slice(), ["bad.bin".to_string()]);

    // The expected value survives a restart of the app.
    mgr.save_records();
    let again = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    let reloaded = find(&again, &d2.id);
    assert_eq!(reloaded.hash_ok, Some(false));
    assert_eq!(reloaded.expected_hash.as_deref(), Some("0".repeat(64).as_str()));

    // The manual calculation gives all three digests and reports progress.
    mgr.start_checksum(&d.id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let st = loop {
        let st = mgr.checksum_state(&d.id);
        if !st.running && (st.result.is_some() || st.error.is_some()) {
            break st;
        }
        assert!(Instant::now() < deadline, "checksum never finished");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let got = st.result.expect("a result");
    assert_eq!(got, want);
    assert_eq!(st.done, data.len() as u64);
    assert!(parse_expected(&got.md5).is_some() && parse_expected(&got.sha1).is_some());

    // Not available for something that has not finished.
    let slow = serve(data.clone(), true, 256 * 1024).await;
    let d3 = mgr.add(slow, Some("slow.bin".into()), None, true, vec![]).await.unwrap();
    assert!(mgr.start_checksum(&d3.id).is_err());
    mgr.pause(&d3.id).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn checksum_can_be_cancelled() {
    use std::sync::atomic::AtomicBool;
    let dir = temp_dir("sumcancel");
    // A file big enough that the calculation outlasts the cancel.
    let big = dir.join("big.bin");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&big).unwrap();
        let block = vec![7u8; 1024 * 1024];
        for _ in 0..256 {
            f.write_all(&block).unwrap();
        }
    }
    let cancel = AtomicBool::new(false);
    let mut calls = 0;
    let res = downlite_lib::engine::checksum::compute(&big, None, &cancel, |done, total| {
        calls += 1;
        assert!(done <= total);
        if done > 16 * 1024 * 1024 {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    assert_eq!(res.unwrap_err(), "Cancelled");
    assert!(calls > 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn finish_action_fires_once_when_everything_is_done() {
    use std::sync::atomic::Ordering;
    let data = test_data(4 * 1024 * 1024);
    let slow = serve(data.clone(), true, 512 * 1024).await; // about 1 s a segment
    let fast = serve(data.clone(), true, 0).await;
    let dir = temp_dir("finish");
    let spy = Arc::new(Spy::default());
    let mgr = DownloadManager::new(Box::new(SpyEvents(spy.clone())), dir.join("data"), dir.join("dl"));

    assert!(mgr.set_finish_action("reboot").is_err());
    assert_eq!(mgr.finish_action(), "none");

    // Armed while nothing runs: it waits, it does not fire at once.
    mgr.set_finish_action("exit").unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(spy.done_actions.lock().unwrap().is_empty());
    assert_eq!(mgr.finish_action(), "exit");

    // A slow and a fast download: the fast one ending is not "everything".
    let s = mgr.add(slow, Some("slow.bin".into()), None, true, vec![]).await.unwrap();
    let f = mgr.add(fast, Some("fast.bin".into()), None, true, vec![]).await.unwrap();
    wait_for(&mgr, &f.id, 30, |d| d.status == Status::Completed).await;
    assert!(spy.done_actions.lock().unwrap().is_empty(), "fired while the slow one was still running");
    wait_for(&mgr, &s.id, 60, |d| d.status == Status::Completed).await;

    // A torrent that is still downloading keeps it waiting.
    spy.others.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(spy.done_actions.lock().unwrap().is_empty(), "fired while a torrent was still downloading");
    spy.others.store(false, Ordering::Relaxed);

    let deadline = Instant::now() + Duration::from_secs(10);
    while spy.done_actions.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the action never fired");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(spy.done_actions.lock().unwrap().as_slice(), ["exit".to_string()]);
    assert_eq!(mgr.finish_action(), "none", "it resets after firing");

    // And it only fires once.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert_eq!(spy.done_actions.lock().unwrap().len(), 1);

    // Armed again, then switched off: nothing fires.
    mgr.set_finish_action("shutdown").unwrap();
    mgr.set_finish_action("none").unwrap();
    let again = mgr.add(serve(data.clone(), true, 0).await, Some("again.bin".into()), None, true, vec![]).await.unwrap();
    wait_for(&mgr, &again.id, 30, |d| d.status == Status::Completed).await;
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert_eq!(spy.done_actions.lock().unwrap().len(), 1);
}

// ------------------------------------------------------------------ flaky server

/// A server whose behaviour the test changes while downloads run.
struct Ctl {
    /// Accept and hang up at once, like a dropped connection.
    down: std::sync::atomic::AtomicBool,
    /// Answer every request with this status (0 = serve the file).
    status: std::sync::atomic::AtomicU16,
    /// Bytes per second per connection (0 = no limit).
    bps: usize,
    requests: std::sync::atomic::AtomicUsize,
}

impl Ctl {
    fn new(bps: usize) -> Arc<Ctl> {
        Arc::new(Ctl {
            down: Default::default(),
            status: Default::default(),
            bps,
            requests: Default::default(),
        })
    }
}

async fn serve_ctl(data: Arc<Vec<u8>>, ctl: Arc<Ctl>) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            ctl.requests.fetch_add(1, Relaxed);
            if ctl.down.load(Relaxed) {
                drop(sock);
                continue;
            }
            let (data, ctl) = (data.clone(), ctl.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut req = Vec::new();
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = match sock.read(&mut buf).await { Ok(0) | Err(_) => return, Ok(n) => n };
                    req.extend_from_slice(&buf[..n]);
                }
                let code = ctl.status.load(Relaxed);
                if code != 0 {
                    let head = format!("HTTP/1.1 {code} Nope\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    let _ = sock.write_all(head.as_bytes()).await;
                    return;
                }
                let text = String::from_utf8_lossy(&req).to_lowercase();
                let range = text.lines().find_map(|l| l.strip_prefix("range: bytes=")).map(str::to_string);
                let total = data.len();
                let (a, b) = match range {
                    Some(r) => {
                        let (a, b) = r.trim().split_once('-').unwrap();
                        let a: usize = a.parse().unwrap();
                        let b: usize = if b.is_empty() { total - 1 } else { b.parse::<usize>().unwrap().min(total - 1) };
                        (a, b)
                    }
                    None => (0, total - 1),
                };
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\
                     Content-Range: bytes {a}-{b}/{total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    b + 1 - a
                );
                if sock.write_all(head.as_bytes()).await.is_err() { return; }
                let chunk = 32 * 1024;
                let mut pos = a;
                while pos <= b {
                    if ctl.down.load(Relaxed) { return; } // drop it mid-body
                    let e = (pos + chunk).min(b + 1);
                    if sock.write_all(&data[pos..e]).await.is_err() { return; }
                    pos = e;
                    if ctl.bps > 0 {
                        tokio::time::sleep(Duration::from_secs_f64(chunk as f64 / ctl.bps as f64)).await;
                    }
                }
            });
        }
    });
    format!("http://{addr}/files/flaky.bin")
}

async fn wait_status(mgr: &DownloadManager, id: &str, secs: u64, want: Status) -> DownloadView {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let d = find(mgr, id);
        if d.status == want { return d; }
        assert!(Instant::now() < deadline, "wanted {:?}, last state {:?} ({:?}) {}/{:?}", want, d.status, d.error, d.downloaded, d.total_size);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn quick_manager(dir: &PathBuf) -> Arc<DownloadManager> {
    let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    mgr.set_retry_unit_ms(20);
    mgr.set_reconnect_timing(Duration::from_millis(150), Duration::from_millis(600));
    mgr
}

#[tokio::test(flavor = "multi_thread")]
async fn download_waits_out_a_dropped_connection_and_finishes() {
    use std::sync::atomic::Ordering::Relaxed;
    let data = test_data(8 * 1024 * 1024);
    let ctl = Ctl::new(1024 * 1024); // 8 connections x 1 MB/s
    let url = serve_ctl(data.clone(), ctl.clone()).await;
    let dir = temp_dir("net-drop");
    let mgr = quick_manager(&dir);
    let d = mgr.add(url, Some("flaky.bin".into()), None, true, vec![]).await.unwrap();

    wait_for(&mgr, &d.id, 20, |d| d.downloaded > 1024 * 1024).await;
    ctl.down.store(true, Relaxed); // the network goes away
    let waiting = wait_status(&mgr, &d.id, 20, Status::Waiting).await;
    assert!(waiting.error.is_some());
    // It stays waiting, not failed, while the network is away.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let still = find(&mgr, &d.id);
    assert_eq!(still.status, Status::Waiting, "gave up: {:?}", still.error);
    assert!(ctl.requests.load(Relaxed) > 8, "it should keep probing");

    ctl.down.store(false, Relaxed); // and comes back
    let done = wait_status(&mgr, &d.id, 60, Status::Completed).await;
    assert!(done.error.is_none());
    let out = std::fs::read(dir.join("dl").join("flaky.bin")).unwrap();
    assert!(out == *data, "content differs after reconnecting");
}

#[tokio::test(flavor = "multi_thread")]
async fn permanent_errors_do_not_wait_or_loop() {
    use std::sync::atomic::Ordering::Relaxed;
    let data = test_data(6 * 1024 * 1024);

    // 403 in the middle of a download: failed at once, nothing is retried.
    let ctl = Ctl::new(1024 * 1024);
    let url = serve_ctl(data.clone(), ctl.clone()).await;
    let dir = temp_dir("perm403");
    let mgr = quick_manager(&dir);
    let d = mgr.add(url, Some("a.bin".into()), None, true, vec![]).await.unwrap();
    wait_for(&mgr, &d.id, 20, |d| d.downloaded > 512 * 1024).await;
    // The connections that are open keep streaming, so hang them up: the new
    // requests they make meet the 403.
    ctl.status.store(403, Relaxed);
    ctl.down.store(true, Relaxed);
    tokio::time::sleep(Duration::from_millis(100)).await;
    ctl.down.store(false, Relaxed);
    let failed = wait_status(&mgr, &d.id, 20, Status::Error).await;
    assert!(failed.error.unwrap().contains("403"));
    let seen = ctl.requests.load(Relaxed);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(ctl.requests.load(Relaxed), seen, "it kept asking after a 403");
    assert_eq!(find(&mgr, &d.id).status, Status::Error);

    // Network drop, and when it is back the file is gone (404): the wait ends in a failure, not a loop.
    let ctl = Ctl::new(1024 * 1024);
    let url = serve_ctl(data.clone(), ctl.clone()).await;
    let mgr = quick_manager(&temp_dir("perm404"));
    let d = mgr.add(url, Some("b.bin".into()), None, true, vec![]).await.unwrap();
    wait_for(&mgr, &d.id, 20, |d| d.downloaded > 512 * 1024).await;
    ctl.down.store(true, Relaxed);
    wait_status(&mgr, &d.id, 20, Status::Waiting).await;
    ctl.status.store(404, Relaxed);
    ctl.down.store(false, Relaxed);
    let failed = wait_status(&mgr, &d.id, 20, Status::Error).await;
    assert!(failed.error.unwrap().contains("404"));
    let seen = ctl.requests.load(Relaxed);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(ctl.requests.load(Relaxed), seen, "it kept asking after a 404");

    // A folder that cannot be created (here a file stands in the way): failed, not waiting.
    let ctl = Ctl::new(0);
    let url = serve_ctl(data.clone(), ctl.clone()).await;
    let dir = temp_dir("permdisk");
    let mgr = quick_manager(&dir);
    std::fs::write(dir.join("blocker"), b"x").unwrap();
    let bad_dir = dir.join("blocker").join("sub").to_string_lossy().to_string();
    let d = mgr.add(url, Some("c.bin".into()), Some(bad_dir), true, vec![]).await.unwrap();
    let failed = wait_status(&mgr, &d.id, 20, Status::Error).await;
    assert!(failed.error.unwrap().contains("Cannot create folder"));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_auto_reconnect_a_dropped_connection_fails() {
    use std::sync::atomic::Ordering::Relaxed;
    let data = test_data(6 * 1024 * 1024);
    let ctl = Ctl::new(1024 * 1024);
    let url = serve_ctl(data.clone(), ctl.clone()).await;
    let dir = temp_dir("noreconnect");
    let mgr = quick_manager(&dir);
    let mut s = mgr.settings();
    s.auto_reconnect = false;
    mgr.update_settings(s).unwrap();
    let d = mgr.add(url, Some("n.bin".into()), None, true, vec![]).await.unwrap();
    wait_for(&mgr, &d.id, 20, |d| d.downloaded > 512 * 1024).await;
    ctl.down.store(true, Relaxed);
    wait_status(&mgr, &d.id, 30, Status::Error).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_download_can_be_stopped_and_retried_by_hand() {
    use std::sync::atomic::Ordering::Relaxed;
    let data = test_data(6 * 1024 * 1024);
    let ctl = Ctl::new(1024 * 1024);
    let url = serve_ctl(data.clone(), ctl.clone()).await;
    let dir = temp_dir("wait-stop");
    let mgr = quick_manager(&dir);
    // long waits, so only "retry now" can get it going quickly
    mgr.set_reconnect_timing(Duration::from_secs(30), Duration::from_secs(30));
    let d = mgr.add(url, Some("w.bin".into()), None, true, vec![]).await.unwrap();
    wait_for(&mgr, &d.id, 20, |d| d.downloaded > 512 * 1024).await;
    ctl.down.store(true, Relaxed);
    wait_status(&mgr, &d.id, 20, Status::Waiting).await;
    ctl.down.store(false, Relaxed);
    mgr.start(&d.id).unwrap(); // "Resume" on a waiting download = try now
    wait_status(&mgr, &d.id, 20, Status::Completed).await;

    // Stopping while it waits ends in Stopped, not in an error.
    let ctl = Ctl::new(1024 * 1024);
    let url = serve_ctl(data.clone(), ctl.clone()).await;
    let d = mgr.add(url, Some("w2.bin".into()), None, true, vec![]).await.unwrap();
    wait_for(&mgr, &d.id, 20, |d| d.downloaded > 512 * 1024).await;
    ctl.down.store(true, Relaxed);
    wait_status(&mgr, &d.id, 20, Status::Waiting).await;
    mgr.pause(&d.id).unwrap();
    let p = wait_status(&mgr, &d.id, 10, Status::Paused).await;
    assert!(p.error.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn running_downloads_resume_at_start_and_stopped_ones_stay_stopped() {
    let data = test_data(12 * 1024 * 1024);
    let url = serve_ctl(data.clone(), Ctl::new(1024 * 1024)).await;
    let url2 = serve_ctl(data.clone(), Ctl::new(1024 * 1024)).await;
    let url3 = serve_ctl(data.clone(), Ctl::new(1024 * 1024)).await;
    let dir = temp_dir("resume");

    for resume_on in [false, true] {
        let _ = std::fs::remove_dir_all(dir.join("data"));
        let _ = std::fs::remove_dir_all(dir.join("dl"));
        let mgr = quick_manager(&dir);
        let mut s = mgr.settings();
        s.resume_on_start = resume_on;
        s.max_active = 1; // the second one waits its turn
        mgr.update_settings(s).unwrap();
        let running = mgr.add(url.clone(), Some("running.bin".into()), None, true, vec![]).await.unwrap();
        let queued = mgr.add(url2.clone(), Some("queued.bin".into()), None, true, vec![]).await.unwrap();
        let stopped = mgr.add(url3.clone(), Some("stopped.bin".into()), None, false, vec![]).await.unwrap();
        wait_for(&mgr, &running.id, 20, |d| d.downloaded > 1024 * 1024).await;
        assert_eq!(find(&mgr, &queued.id).status, Status::Queued);
        assert_eq!(find(&mgr, &stopped.id).status, Status::Paused);

        // The app closes: what was running is remembered.
        mgr.shutdown();
        wait_status(&mgr, &running.id, 10, Status::Paused).await;
        mgr.save_records();
        drop(mgr);

        // The next start.
        let mgr = quick_manager(&dir);
        mgr.start_resumed();
        if resume_on {
            wait_for(&mgr, &running.id, 20, |d| d.status.is_active() && d.downloaded > 0).await;
            assert_eq!(find(&mgr, &queued.id).status, Status::Queued, "waits for its slot again");
        } else {
            tokio::time::sleep(Duration::from_millis(600)).await;
            assert_eq!(find(&mgr, &running.id).status, Status::Paused);
            assert_eq!(find(&mgr, &queued.id).status, Status::Paused);
        }
        assert_eq!(find(&mgr, &stopped.id).status, Status::Paused, "a stopped download stays stopped");
        mgr.pause_all();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_found_running_in_the_file_is_resumed_after_a_crash() {
    // No clean shutdown: the saved file still says "downloading".
    let data = test_data(6 * 1024 * 1024);
    let url = serve_ctl(data.clone(), Ctl::new(1024 * 1024)).await;
    let dir = temp_dir("crash");
    let mgr = quick_manager(&dir);
    let mut s = mgr.settings();
    s.resume_on_start = true;
    mgr.update_settings(s).unwrap();
    let d = mgr.add(url, Some("crash.bin".into()), None, true, vec![]).await.unwrap();
    wait_for(&mgr, &d.id, 20, |d| d.downloaded > 512 * 1024).await;
    mgr.save_records(); // as the ticker does, while it runs
    let again = quick_manager(&dir);
    again.start_resumed();
    wait_status(&again, &d.id, 60, Status::Completed).await;
    drop(mgr);
}

// ------------------------------------------------------------------ speed limits

/// Seconds a 3 MB download takes under a global and a per-download limit (KiB/s, 0 = none).
async fn timed_download(mgr: &Arc<DownloadManager>, url: &str, name: &str, global: u64, own: u64) -> f64 {
    let mut s = mgr.settings();
    s.speed_limit_kbps = global;
    mgr.update_settings(s).unwrap();
    let d = mgr.add(url.to_string(), Some(name.into()), None, false, vec![]).await.unwrap();
    mgr.set_download_limit(&d.id, own).unwrap();
    assert_eq!(find(mgr, &d.id).speed_limit_kbps, own);
    let started = Instant::now();
    mgr.start(&d.id).unwrap();
    wait_for(mgr, &d.id, 60, |d| d.status == Status::Completed).await;
    started.elapsed().as_secs_f64()
}

#[tokio::test(flavor = "multi_thread")]
async fn per_download_limit_and_global_limit_the_tighter_one_wins() {
    let data = test_data(3 * 1024 * 1024);
    let url = serve(data.clone(), true, 0).await;
    let dir = temp_dir("limits");
    let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));

    // 3 MB at 1 MB/s with a one second burst: about 2 s. Unlimited: well under a second.
    let free = timed_download(&mgr, &url, "free.bin", 0, 0).await;
    let global_only = timed_download(&mgr, &url, "g.bin", 1024, 0).await;
    let own_only = timed_download(&mgr, &url, "o.bin", 0, 1024).await;
    let own_tighter = timed_download(&mgr, &url, "ot.bin", 8192, 1024).await;
    let global_tighter = timed_download(&mgr, &url, "gt.bin", 1024, 8192).await;
    println!("free {free:.2}s, global {global_only:.2}s, own {own_only:.2}s, own tighter {own_tighter:.2}s, global tighter {global_tighter:.2}s");
    assert!(free < 1.5, "unlimited took {free:.2}s");
    for (what, secs) in [("global", global_only), ("own", own_only), ("own tighter", own_tighter), ("global tighter", global_tighter)] {
        assert!(secs > 1.5, "{what} limit did not slow the download: {secs:.2}s");
        assert!(secs < 6.0, "{what} limit slowed it too much: {secs:.2}s");
    }
    // A limit can be changed while it runs, and lifted again.
    let slow = serve(data.clone(), true, 0).await;
    let mut s = mgr.settings();
    s.speed_limit_kbps = 0;
    mgr.update_settings(s).unwrap();
    let d = mgr.add(slow, Some("live.bin".into()), None, false, vec![]).await.unwrap();
    mgr.set_download_limit(&d.id, 256).unwrap();
    mgr.start(&d.id).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(find(&mgr, &d.id).downloaded < 2 * 1024 * 1024, "the limit is not holding it back");
    mgr.set_download_limit(&d.id, 0).unwrap();
    wait_for(&mgr, &d.id, 20, |d| d.status == Status::Completed).await;
    assert!(mgr.set_download_limit("nope", 5).is_err());

    // The limit is saved with the download.
    mgr.set_download_limit(&d.id, 321).unwrap();
    mgr.save_records();
    let again = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    assert_eq!(find(&again, &d.id).speed_limit_kbps, 321);
}

#[tokio::test(flavor = "multi_thread")]
async fn bandwidth_schedule_changes_the_global_limit_as_time_passes() {
    use downlite_lib::engine::model::{Bandwidth, BandwidthRule};
    use std::sync::atomic::Ordering;

    let dir = temp_dir("bw");
    let spy = Arc::new(Spy::default());
    let mgr = DownloadManager::new(Box::new(SpyEvents(spy.clone())), dir.join("data"), dir.join("dl"));
    // 500 KB/s the rest of the day, unlimited 03:00-04:00 (like "unlimited at night")
    let mut s = mgr.settings();
    s.speed_limit_kbps = 500;
    s.bandwidth = Bandwidth {
        enabled: true,
        rules: vec![BandwidthRule { days: [true; 7], start: "03:00".into(), end: "04:00".into(), limit_kbps: 0 }],
    };
    mgr.update_settings(s).unwrap();

    // Make "now" 02:59, then 03:01 and 04:01, without waiting for the real clock.
    let minute_now = {
        use chrono::Timelike;
        let n = chrono::Local::now();
        (n.hour() * 60 + n.minute()) as i64
    };
    let to = |target: i64| target - minute_now;
    mgr.set_clock_offset_minutes(to(2 * 60 + 59));
    assert_eq!(mgr.effective_speed_limit_kbps(), 500);
    mgr.set_clock_offset_minutes(to(3 * 60 + 1));
    assert_eq!(mgr.effective_speed_limit_kbps(), 0, "unlimited inside the range");

    // The engine notices on its own tick and tells the host (which tells the torrents).
    let wait_for_limit = |want: u64| {
        let spy = spy.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(5);
            while spy.limits.lock().unwrap().last() != Some(&want) {
                assert!(Instant::now() < deadline, "limit {want} never announced: {:?}", spy.limits.lock().unwrap());
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    wait_for_limit(0).await;
    mgr.set_clock_offset_minutes(to(4 * 60 + 1));
    wait_for_limit(500).await;
    mgr.set_clock_offset_minutes(to(3 * 60 + 30));
    wait_for_limit(0).await;
    let _ = spy.others.load(Ordering::Relaxed);

    // Invalid ranges are refused; the schedule survives a restart.
    let mut bad = mgr.settings();
    bad.bandwidth.rules[0].start = "25:00".into();
    assert!(mgr.update_settings(bad).is_err());
    let mut nodays = mgr.settings();
    nodays.bandwidth.rules[0].days = [false; 7];
    assert!(mgr.update_settings(nodays).is_err());
    let again = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    assert_eq!(again.settings().bandwidth.rules.len(), 1);
    assert_eq!(again.settings().bandwidth.rules[0].end, "04:00");
}
