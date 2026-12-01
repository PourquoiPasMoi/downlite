//! The optional yt-dlp support, against a stand-in program (tests/fixtures/ytdlp_stub.rs,
//! built here with rustc) and a local server that plays GitHub. The real
//! yt-dlp is never downloaded.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use downlite_lib::engine::manager::YtRequest;
use downlite_lib::engine::model::{DownloadView, Settings, Status};
use downlite_lib::engine::DownloadManager;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static STUB: OnceLock<PathBuf> = OnceLock::new();

/// Compile the stand-in once per test run.
fn stub() -> PathBuf {
    STUB.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("downlite-ytdlp-stub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("yt-dlp-stub.exe");
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ytdlp_stub.rs");
        let out = std::process::Command::new("rustc")
            .args(["--edition", "2021", "-O", "-o"])
            .arg(&exe)
            .arg(&src)
            .output()
            .expect("rustc is needed to build the test stand-in");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        exe
    })
    .clone()
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("downlite-ytdlp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn manager(dir: &PathBuf) -> Arc<DownloadManager> {
    let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    mgr.set_retry_unit_ms(20);
    mgr
}

fn enable(mgr: &Arc<DownloadManager>, path: &PathBuf) {
    let mut s: Settings = mgr.settings();
    s.ytdlp.enabled = true;
    s.ytdlp.path = path.to_string_lossy().to_string();
    mgr.update_settings(s).unwrap();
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
        assert!(Instant::now() < deadline, "timed out: {:?} {}/{:?}", d.status, d.downloaded, d.total_size);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn byte(i: u64) -> u8 {
    (i.wrapping_mul(2654435761) >> 7) as u8
}

fn req(url: &str, format: &str, name: Option<&str>) -> YtRequest {
    YtRequest {
        url: url.into(),
        headers: vec![("Referer".into(), "https://site.example/page".into()), ("Cookie".into(), "a=b".into())],
        format_id: format.into(),
        file_name: name.map(str::to_string),
        save_dir: None,
        start: true,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn it_is_off_by_default_and_nothing_is_fetched() {
    let dir = temp_dir("off");
    let mgr = manager(&dir);
    let s = mgr.settings();
    assert!(!s.ytdlp.enabled && s.ytdlp.path.is_empty());
    let e = mgr.ytdlp_formats("https://example.com/v", &[]).await.unwrap_err();
    assert!(e.contains("switched off"), "{e}");
    assert!(mgr.add_ytdlp(req("https://example.com/v", "18", None)).await.is_err());
    assert!(!mgr.ytdlp_status(None).found, "nothing in the data folder");
    // an old settings file (no ytdlp field) loads with it off
    let old = temp_dir("old");
    std::fs::create_dir_all(old.join("data")).unwrap();
    std::fs::write(old.join("data").join("settings.json"), r#"{"connections":4}"#).unwrap();
    let m2 = manager(&old);
    assert!(!m2.settings().ytdlp.enabled);
    // the default place is DownLite's own data folder
    assert!(m2.ytdlp_exe(None).ends_with("data/yt-dlp.exe") || m2.ytdlp_exe(None).ends_with("data\\yt-dlp.exe"));
}

#[tokio::test(flavor = "multi_thread")]
async fn formats_are_listed_and_a_page_downloads_as_a_normal_row() {
    let dir = temp_dir("run");
    let log = dir.join("dl").join("Video").join("stub.log");
    let mgr = manager(&dir);
    enable(&mgr, &stub());

    assert_eq!(mgr.ytdlp_check(None).await.unwrap(), "2099.01.02");
    let info = mgr.ytdlp_formats("https://site.example/watch?v=1", &[]).await.unwrap();
    assert_eq!(info.title, "Stub video: part one");
    assert!((info.duration - 12.5).abs() < 1e-9);
    let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
    if info.ffmpeg {
        assert!(ids.contains(&"137+bestaudio/137"));
    } else {
        assert_eq!(ids, vec!["22", "18", "140"], "single files only, best picture first, then sound");
    }
    assert!(!ids.contains(&"hls-1"), "fragmented formats are not offered");

    let v = mgr.add_ytdlp(req("https://site.example/watch?v=1", "22", Some("My clip.webm"))).await.unwrap();
    assert_eq!(v.file_name, "My clip.mp4", "the format's own extension");
    assert_eq!(v.stream.as_deref(), Some("ytdlp"));
    assert!(v.note.as_deref().unwrap().contains("yt-dlp"));
    let mut speeds = 0;
    let mut saw_segment = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let d = find(&mgr, &v.id);
        if d.speed > 0 { speeds += 1; }
        if let Some(s) = d.segments.first() {
            saw_segment = true;
            assert_eq!((s.start, s.end), (0, 1_000_000));
            assert!(s.downloaded <= 1_000_000);
        }
        if d.status == Status::Completed { break; }
        assert!(d.status != Status::Error, "{:?}", d.error);
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(saw_segment && speeds > 0, "progress and speed reach the row");
    let path = dir.join("dl").join("Video").join("My clip.mp4");
    let got = std::fs::read(&path).unwrap();
    assert_eq!(got.len(), 1_000_000);
    assert!(got.iter().enumerate().all(|(i, b)| *b == byte(i as u64)));
    let done = find(&mgr, &v.id);
    assert_eq!((done.total_size, done.downloaded), (Some(1_000_000), 1_000_000));

    // the stand-in saw the browser's headers, and a per-download limit
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("--referer | https://site.example/page"), "{text}");
    assert!(text.contains("--add-header | Cookie:a=b"), "{text}");
    assert!(text.contains("--ignore-config") && text.contains("--no-playlist"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_kills_the_program_and_resuming_continues_the_part() {
    let dir = temp_dir("pause");
    let log = dir.join("dl").join("Video").join("stub.log");
    let mgr = manager(&dir);
    enable(&mgr, &stub());
    let mut s = mgr.settings();
    s.proxy.mode = "manual".into();
    s.proxy.kind = "http".into();
    s.proxy.host = "127.0.0.1".into();
    s.proxy.port = 9;
    mgr.update_settings(s).unwrap();
    let mut r = req("https://site.example/watch?v=2", "22", Some("paused"));
    r.start = false;
    let v = mgr.add_ytdlp(r).await.unwrap();
    mgr.set_download_limit(&v.id, 500).unwrap();
    mgr.start(&v.id).unwrap();
    wait_for(&mgr, &v.id, 20, |d| d.downloaded >= 200_000).await;
    mgr.pause(&v.id).unwrap();
    let p = wait_for(&mgr, &v.id, 10, |d| d.status == Status::Paused).await;
    assert!(p.downloaded < 1_000_000);
    let final_dir = dir.join("dl").join("Video");
    assert!(final_dir.join("paused.mp4.part").exists(), "the partial file stays");
    assert!(!final_dir.join("paused.mp4").exists());
    let part_len = std::fs::metadata(final_dir.join("paused.mp4.part")).unwrap().len();
    assert!(part_len > 0 && part_len < 1_000_000);

    mgr.start(&v.id).unwrap();
    wait_for(&mgr, &v.id, 30, |d| d.status == Status::Completed).await;
    let got = std::fs::read(final_dir.join("paused.mp4")).unwrap();
    assert!(got.iter().enumerate().all(|(i, b)| *b == byte(i as u64)) && got.len() == 1_000_000);
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("RESUMED"), "the second run found the partial file: {text}");
    assert!(text.contains("--limit-rate | 500K"), "the per-download limit goes to yt-dlp: {text}");
    assert!(text.contains("--proxy | http://127.0.0.1:9"), "so does the proxy: {text}");
    assert!(!final_dir.join("paused.mp4.part").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_shows_yt_dlps_own_words() {
    let dir = temp_dir("fail");
    let mgr = manager(&dir);
    enable(&mgr, &stub());
    // listing fails with the reason
    let e = mgr.ytdlp_formats("https://site.example/fail", &[]).await.unwrap_err();
    assert!(e.contains("Unsupported URL"), "{e}");
    // a missing program is reported where it is expected
    let mut s = mgr.settings();
    s.ytdlp.path = dir.join("nope.exe").to_string_lossy().to_string();
    mgr.update_settings(s).unwrap();
    let e = mgr.ytdlp_formats("https://site.example/v", &[]).await.unwrap_err();
    assert!(e.contains("not found"), "{e}");
    assert!(mgr.ytdlp_check(None).await.unwrap_err().contains("no file"));
}

// ----------------------------------------------------------- the release lookup

async fn serve_github(exe: Arc<Vec<u8>>, digest: String) -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let h = hits.clone();
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let _ = log;
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (exe, digest, h) = (exe.clone(), digest.clone(), h.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let mut req = Vec::new();
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = match sock.read(&mut buf).await { Ok(0) | Err(_) => return, Ok(n) => n };
                    req.extend_from_slice(&buf[..n]);
                }
                h.fetch_add(1, Relaxed);
                let path = String::from_utf8_lossy(&req).split(' ').nth(1).unwrap_or("/").to_string();
                let (ctype, body): (&str, Vec<u8>) = if path.starts_with("/release") {
                    let json = format!(
                        r#"{{"tag_name":"2099.01.02","assets":[{{"name":"yt-dlp","size":5,"browser_download_url":"x"}},{{"name":"yt-dlp.exe","size":{},"browser_download_url":"http://{addr}/dl/yt-dlp.exe","digest":"sha256:{digest}"}}]}}"#,
                        exe.len()
                    );
                    ("application/json", json.into_bytes())
                } else {
                    ("application/octet-stream", exe.to_vec())
                };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: {ctype}\r\nConnection: close\r\n\r\n", body.len());
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    (format!("http://{addr}/release"), hits)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_release_is_looked_up_and_downloaded_only_when_asked_and_checked() {
    let exe: Arc<Vec<u8>> = Arc::new((0..300_000u32).map(|i| (i % 251) as u8).collect());
    let good = format!("{:x}", Sha256::digest(exe.as_slice()));
    let (api, hits) = serve_github(exe.clone(), good).await;
    let dir = temp_dir("install");
    let mgr = manager(&dir);
    mgr.set_ytdlp_api(Some(api.clone()));

    // turning the feature on, listing, checking the status: no request at all
    enable(&mgr, &dir.join("data").join("yt-dlp.exe"));
    assert!(!mgr.ytdlp_status(None).found);
    assert_eq!(hits.load(Relaxed), 0, "nothing is fetched on its own");

    // the lookup shows the size and fetches only the listing
    let rel = mgr.ytdlp_release().await.unwrap();
    assert_eq!((rel.version.as_str(), rel.size), ("2099.01.02", 300_000));
    assert_eq!(hits.load(Relaxed), 1);
    assert!(!dir.join("data").join("yt-dlp.exe").exists(), "the lookup downloads nothing");

    // the second step downloads it, with progress, into the data folder
    let seen = Arc::new(AtomicUsize::new(0));
    let s2 = seen.clone();
    let path = mgr.ytdlp_install(move |done, total| { assert_eq!(total, 300_000); s2.store(done as usize, Relaxed); }).await.unwrap();
    assert_eq!(PathBuf::from(&path), dir.join("data").join("yt-dlp.exe"));
    assert_eq!(std::fs::read(&path).unwrap(), *exe);
    assert_eq!(seen.load(Relaxed), 300_000);
    assert!(mgr.ytdlp_status(None).found);

    // a file that does not match the listed checksum is deleted, not kept
    let (api2, _) = serve_github(exe.clone(), "0".repeat(64)).await;
    let dir2 = temp_dir("install-bad");
    let m2 = manager(&dir2);
    m2.set_ytdlp_api(Some(api2));
    let e = m2.ytdlp_install(|_, _| {}).await.unwrap_err();
    assert!(e.contains("checksum") && e.contains("deleted"), "{e}");
    assert!(!dir2.join("data").join("yt-dlp.exe").exists() && !dir2.join("data").join("yt-dlp.exe.part").exists());
}
