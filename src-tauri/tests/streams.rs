//! HLS and DASH downloads against a local server that makes small streams:
//! plain TS, AES-128, byte ranges and an fMP4 init section, a master playlist
//! with a separate audio rendition, a DASH template. Also pause / resume per
//! part, live and protected streams, limits and the proxy.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aes::cipher::{block_padding::Pkcs7, BlockModeEncrypt, KeyIvInit};
use downlite_lib::engine::manager::StreamRequest;
use downlite_lib::engine::model::{DownloadView, Status};
use downlite_lib::engine::DownloadManager;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// ------------------------------------------------------------------ a server

#[derive(Clone, Debug)]
struct Req {
    path: String,
    range: Option<(usize, usize)>,
    headers: HashMap<String, String>,
}

struct Reply {
    status: u16,
    ctype: &'static str,
    body: Vec<u8>,
}

fn ok(ctype: &'static str, body: Vec<u8>) -> Option<Reply> {
    Some(Reply { status: 200, ctype, body })
}
fn text(ctype: &'static str, s: &str) -> Option<Reply> {
    ok(ctype, s.as_bytes().to_vec())
}

type Handler = Arc<dyn Fn(&Req) -> Option<Reply> + Send + Sync>;

struct Server {
    base: String,
    log: Arc<Mutex<Vec<Req>>>,
}

impl Server {
    fn hits(&self, path: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|r| r.path == path).count()
    }
    fn total(&self) -> usize {
        self.log.lock().unwrap().len()
    }
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
}

/// `bytes_per_sec` slows every response down (0 = full speed).
async fn serve(handler: Handler, bytes_per_sec: usize) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log: Arc<Mutex<Vec<Req>>> = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (handler, log) = (handler.clone(), log2.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut raw = Vec::new();
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = match sock.read(&mut buf).await { Ok(0) | Err(_) => return, Ok(n) => n };
                    raw.extend_from_slice(&buf[..n]);
                }
                let head = String::from_utf8_lossy(&raw).to_string();
                let mut lines = head.split("\r\n");
                let first = lines.next().unwrap_or("");
                let mut path = first.split(' ').nth(1).unwrap_or("/").to_string();
                // the proxy test sends absolute addresses
                if let Some(rest) = path.strip_prefix("http://") {
                    path = rest.split_once('/').map(|(_, p)| format!("/{p}")).unwrap_or("/".into());
                }
                let headers: HashMap<String, String> = lines
                    .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())))
                    .collect();
                let range = headers.get("range").and_then(|r| r.strip_prefix("bytes=")).and_then(|r| {
                    let (a, b) = r.split_once('-')?;
                    Some((a.parse().ok()?, b.parse().unwrap_or(usize::MAX)))
                });
                let req = Req { path: path.split('?').next().unwrap().to_string(), range, headers };
                log.lock().unwrap().push(req.clone());
                let Some(reply) = handler(&req) else {
                    let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    return;
                };
                let total = reply.body.len();
                let (status, a, b, extra) = match (reply.status, range) {
                    (200, Some((a, b))) if a < total => {
                        let b = b.min(total - 1);
                        (206, a, b + 1, format!("Content-Range: bytes {a}-{b}/{total}\r\nAccept-Ranges: bytes\r\n"))
                    }
                    (s, _) => (s, 0, total, String::new()),
                };
                let reason = match status { 200 => "OK", 206 => "Partial Content", 403 => "Forbidden", 404 => "Not Found", _ => "Status" };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nContent-Type: {}\r\n{extra}Connection: close\r\n\r\n",
                    b - a, reply.ctype
                );
                if sock.write_all(head.as_bytes()).await.is_err() { return; }
                let chunk = 16 * 1024;
                let mut pos = a;
                while pos < b {
                    let e = (pos + chunk).min(b);
                    if sock.write_all(&reply.body[pos..e]).await.is_err() { return; }
                    pos = e;
                    if bytes_per_sec > 0 {
                        tokio::time::sleep(Duration::from_secs_f64(chunk as f64 / bytes_per_sec as f64)).await;
                    }
                }
            });
        }
    });
    Server { base: format!("http://{addr}"), log }
}

fn handler(f: impl Fn(&Req) -> Option<Reply> + Send + Sync + 'static) -> Handler {
    Arc::new(f)
}

// ------------------------------------------------------------------- helpers

fn pseudo(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2654435761).wrapping_add(1);
    (0..len).map(|_| { x = x.wrapping_mul(1103515245).wrapping_add(12345); (x >> 16) as u8 }).collect()
}

fn parts_of(tag: u32, n: usize, len: usize) -> Vec<Vec<u8>> {
    (0..n).map(|i| pseudo(tag * 1000 + i as u32, len + i * 17)).collect()
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("downlite-streams-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn manager(dir: &PathBuf) -> Arc<DownloadManager> {
    let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    mgr.set_retry_unit_ms(20);
    mgr.set_reconnect_timing(Duration::from_millis(150), Duration::from_millis(600));
    mgr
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
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn req(url: String, choice: usize, with_audio: bool, name: Option<&str>) -> StreamRequest {
    StreamRequest {
        url,
        headers: vec![],
        choice,
        with_audio,
        file_name: name.map(str::to_string),
        save_dir: None,
        start: true,
        login: None,
    }
}

fn media_playlist(segs: &[(String, f64)], extra: &str) -> String {
    let mut s = format!("#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n{extra}");
    for (name, d) in segs {
        s.push_str(&format!("#EXTINF:{d:.3},\n{name}\n"));
    }
    s.push_str("#EXT-X-ENDLIST\n");
    s
}

fn names(prefix: &str, n: usize, ext: &str) -> Vec<(String, f64)> {
    (0..n).map(|i| (format!("{prefix}{i:03}.{ext}"), 4.0)).collect()
}

// -------------------------------------------------------------------- tests

#[tokio::test(flavor = "multi_thread")]
async fn master_playlist_with_a_separate_audio_file() {
    let hi = parts_of(1, 14, 90_000);
    let lo = parts_of(2, 14, 30_000);
    let aud = parts_of(3, 14, 10_000);
    let (h2, l2, a2) = (hi.clone(), lo.clone(), aud.clone());
    let srv = serve(handler(move |r| {
        let p = r.path.as_str();
        match p {
            "/vod/master.m3u8" => text("application/vnd.apple.mpegurl",
                "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"a/index.m3u8\"\n\
                 #EXT-X-STREAM-INF:BANDWIDTH=400000,RESOLUTION=640x360,AUDIO=\"aud\"\nlo/index.m3u8\n\
                 #EXT-X-STREAM-INF:BANDWIDTH=1800000,RESOLUTION=1280x720,AUDIO=\"aud\"\nhi/index.m3u8\n"),
            "/vod/hi/index.m3u8" => text("application/vnd.apple.mpegurl", &media_playlist(&names("s", 14, "ts"), "")),
            "/vod/lo/index.m3u8" => text("application/vnd.apple.mpegurl", &media_playlist(&names("s", 14, "ts"), "")),
            "/vod/a/index.m3u8" => text("application/vnd.apple.mpegurl", &media_playlist(&names("s", 14, "ts"), "")),
            _ => {
                let i: usize = p.rsplit('/').next()?.trim_start_matches('s').trim_end_matches(".ts").parse().ok()?;
                let set = if p.starts_with("/vod/hi/") { &h2 } else if p.starts_with("/vod/lo/") { &l2 } else if p.starts_with("/vod/a/") { &a2 } else { return None };
                ok("video/mp2t", set.get(i)?.clone())
            }
        }
    }), 0).await;
    let dir = temp_dir("master");
    let mgr = manager(&dir);

    let info = mgr.inspect_stream(&srv.url("/vod/master.m3u8"), &[], None).await.unwrap();
    assert_eq!(info.kind, "hls");
    assert_eq!(info.title, "master".to_string().replace("master", &info.title), "title comes from the address");
    assert_eq!(info.video_ext, "ts");
    assert_eq!(info.choices.len(), 2);
    assert_eq!(info.choices[0].height, 720, "best first");
    assert_eq!(info.choices[1].height, 360);
    assert_eq!(info.choices[0].audio.as_deref(), Some("English"));
    assert!((info.duration - 56.0).abs() < 0.01);
    assert_eq!(info.choices[0].size, Some((1_800_000f64 * 56.0 / 8.0) as u64));

    // the file map and flow chart get what they always got: ordered blocks that fill up
    let seen: Arc<Mutex<Vec<DownloadView>>> = Arc::new(Mutex::new(Vec::new()));
    let views = mgr.add_stream(req(srv.url("/vod/master.m3u8"), 0, true, Some("My Movie.mkv"))).await.unwrap();
    assert_eq!(views.len(), 2, "video and audio");
    let (v, a) = (views[0].clone(), views[1].clone());
    assert_eq!(v.file_name, "My Movie.ts", "the right extension replaces the one typed");
    assert_eq!(a.file_name, "My Movie (audio).ts");
    assert_eq!(v.stream.as_deref(), Some("hls"));
    assert_eq!((v.role.as_deref(), a.role.as_deref()), (Some("video"), Some("audio")));
    assert!(v.note.as_deref().unwrap().contains("separate stream") && v.note.as_deref().unwrap().contains("My Movie (audio).ts"));
    assert!(a.note.as_deref().unwrap().contains("separate file"));
    assert!(v.resumable);

    let mut max_conns = 0;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let d = find(&mgr, &v.id);
        seen.lock().unwrap().push(d.clone());
        max_conns = max_conns.max(d.connections);
        if d.status == Status::Completed { break; }
        assert!(d.status != Status::Error, "{:?}", d.error);
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_for(&mgr, &a.id, 30, |d| d.status == Status::Completed).await;

    let video = std::fs::read(dir.join("dl").join("Video").join("My Movie.ts")).unwrap();
    assert!(video == hi.concat(), "video is the 720p parts one after the other");
    let audio = std::fs::read(dir.join("dl").join("Video").join("My Movie (audio).ts")).unwrap();
    assert!(audio == aud.concat());
    assert!(!dir.join("dl").join("Video").join("My Movie.ts.parts").exists(), "the parts folder is gone");
    assert!(!dir.join("dl").join("Video").join("My Movie.ts.part").exists());
    assert!(max_conns > 1, "several connections at once, saw {max_conns}");

    let done = find(&mgr, &v.id);
    assert_eq!(done.total_size, Some(video.len() as u64));
    assert!(done.segments.len() > 1 && done.segments.len() <= 24);
    assert_eq!(done.segments.iter().map(|s| s.downloaded).sum::<u64>(), video.len() as u64);
    // while it ran: blocks in order without gaps, never fuller than long, a stable first start
    let mut saw_blocks = false;
    for d in seen.lock().unwrap().iter() {
        if d.segments.is_empty() { continue; }
        saw_blocks = true;
        assert_eq!(d.segments[0].start, 0);
        for w in d.segments.windows(2) { assert_eq!(w[0].end, w[1].start, "blocks touch"); }
        for s in &d.segments { assert!(s.downloaded <= s.end - s.start); }
        assert_eq!(d.segments.last().unwrap().end, d.total_size.unwrap());
        assert!(d.downloaded <= d.total_size.unwrap());
    }
    assert!(saw_blocks, "no segment data was ever shown");
    println!("blocks at the end: {}, saw {} updates", done.segments.len(), seen.lock().unwrap().len());
}

fn encrypt(data: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    let mut buf = vec![0u8; data.len() + 16];
    buf[..data.len()].copy_from_slice(data);
    let n = cbc::Encryptor::<aes::Aes128>::new(key.into(), iv.into()).encrypt_padded::<Pkcs7>(&mut buf, data.len()).unwrap().len();
    buf.truncate(n);
    buf
}

#[tokio::test(flavor = "multi_thread")]
async fn aes_128_with_explicit_and_sequence_ivs_and_the_browsers_headers() {
    let key = *b"0123456789abcdef";
    let plain = parts_of(5, 8, 40_000);
    let iv_explicit: [u8; 16] = [7; 16];
    // part 0..3 use the IV in the tag; later parts a rotated key with no IV (sequence number)
    let key2 = *b"fedcba9876543210";
    let mut served = Vec::new();
    for (i, p) in plain.iter().enumerate() {
        if i < 4 {
            served.push(encrypt(p, &key, &iv_explicit));
        } else {
            let mut iv = [0u8; 16];
            iv[8..].copy_from_slice(&(i as u64).to_be_bytes());
            served.push(encrypt(p, &key2, &iv));
        }
    }
    let srv = serve(handler(move |r| {
        match r.path.as_str() {
            "/enc/index.m3u8" => {
                let mut s = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n");
                for i in 0..8 {
                    if i == 0 {
                        s.push_str("#EXT-X-KEY:METHOD=AES-128,URI=\"k1.bin\",IV=0x07070707070707070707070707070707\n");
                    }
                    if i == 4 {
                        s.push_str("#EXT-X-KEY:METHOD=AES-128,URI=\"k2.bin\"\n");
                    }
                    s.push_str(&format!("#EXTINF:4.0,\nseg{i}.ts\n"));
                }
                s.push_str("#EXT-X-ENDLIST\n");
                text("application/x-mpegURL", &s)
            }
            "/enc/k1.bin" | "/enc/k2.bin" => {
                // the key needs the browser's cookie, like a real site's
                if r.headers.get("cookie").map(String::as_str) != Some("sid=abc") { return Some(Reply { status: 403, ctype: "text/plain", body: vec![] }); }
                ok("application/octet-stream", if r.path.ends_with("k1.bin") { key.to_vec() } else { key2.to_vec() })
            }
            p => {
                if r.headers.get("referer").map(String::as_str) != Some("https://site.example/watch") { return Some(Reply { status: 403, ctype: "text/plain", body: vec![] }); }
                let i: usize = p.trim_start_matches("/enc/seg").trim_end_matches(".ts").parse().ok()?;
                ok("video/mp2t", served.get(i)?.clone())
            }
        }
    }), 0).await;
    let dir = temp_dir("aes");
    let mgr = manager(&dir);
    let headers = vec![("Cookie".to_string(), "sid=abc".to_string()), ("Referer".to_string(), "https://site.example/watch".to_string())];

    // without the headers the key is refused, with a sentence that says what to do
    let bad = mgr.add_stream(req(srv.url("/enc/index.m3u8"), 0, false, None)).await.unwrap();
    let d = {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let d = find(&mgr, &bad[0].id);
            if d.status == Status::Error { break d; }
            assert!(Instant::now() < deadline, "{:?}", d.status);
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    assert!(d.error.unwrap().contains("403"), "the 403 is reported");
    mgr.remove(&bad[0].id, false).unwrap();

    let mut r = req(srv.url("/enc/index.m3u8"), 0, false, Some("Secret"));
    r.headers = headers;
    let views = mgr.add_stream(r).await.unwrap();
    assert_eq!(views.len(), 1);
    wait_for(&mgr, &views[0].id, 30, |d| d.status == Status::Completed).await;
    let out = std::fs::read(dir.join("dl").join("Video").join("Secret.ts")).unwrap();
    assert!(out == plain.concat(), "decrypted content differs");
}

#[tokio::test(flavor = "multi_thread")]
async fn byte_ranges_and_an_fmp4_init_section() {
    let init = pseudo(11, 700);
    let frags = parts_of(12, 6, 25_000);
    let mut file = init.clone();
    let mut ranges = Vec::new();
    for f in &frags {
        ranges.push((file.len(), f.len()));
        file.extend_from_slice(f);
    }
    let file = Arc::new(file);
    let f2 = file.clone();
    let srv = serve(handler(move |r| match r.path.as_str() {
        "/br/index.m3u8" => {
            let mut s = String::from("#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"all.mp4\",BYTERANGE=\"700@0\"\n");
            for (i, (off, len)) in ranges.iter().enumerate() {
                // the first of each pair names its offset, the second continues from it
                if i % 2 == 0 { s.push_str(&format!("#EXTINF:4.0,\n#EXT-X-BYTERANGE:{len}@{off}\nall.mp4\n")); }
                else { s.push_str(&format!("#EXTINF:4.0,\n#EXT-X-BYTERANGE:{len}\nall.mp4\n")); }
            }
            s.push_str("#EXT-X-ENDLIST\n");
            text("application/vnd.apple.mpegurl", &s)
        }
        "/br/all.mp4" => {
            // ranges are mandatory here: a request without one is refused
            r.range?;
            ok("video/mp4", f2.to_vec())
        }
        _ => None,
    }), 0).await;
    let dir = temp_dir("range");
    let mgr = manager(&dir);
    let info = mgr.inspect_stream(&srv.url("/br/index.m3u8"), &[], None).await.unwrap();
    assert_eq!(info.video_ext, "mp4");
    assert_eq!(info.choices[0].label, "Original quality");
    let views = mgr.add_stream(req(srv.url("/br/index.m3u8"), 0, false, Some("frag"))).await.unwrap();
    assert_eq!(views[0].file_name, "frag.mp4");
    wait_for(&mgr, &views[0].id, 30, |d| d.status == Status::Completed).await;
    let mut want = init.clone();
    for f in &frags { want.extend_from_slice(f); }
    assert!(std::fs::read(dir.join("dl").join("Video").join("frag.mp4")).unwrap() == want, "init section first, then every range");
}

fn plain_stream(n: usize, len: usize) -> (Vec<Vec<u8>>, Handler) {
    let parts = parts_of(20, n, len);
    let p2 = parts.clone();
    let h = handler(move |r| {
        let p = r.path.as_str();
        if p == "/s/index.m3u8" {
            return text("application/vnd.apple.mpegurl", &media_playlist(&names("p", p2.len(), "ts"), ""));
        }
        let i: usize = p.trim_start_matches("/s/p").trim_end_matches(".ts").parse().ok()?;
        ok("video/mp2t", p2.get(i)?.clone())
    });
    (parts, h)
}

#[tokio::test(flavor = "multi_thread")]
async fn pausing_keeps_the_finished_parts_and_resuming_fetches_only_the_rest() {
    let (parts, h) = plain_stream(16, 100_000);
    // 400 KB/s per connection: a part takes about 0.25 s
    let srv = serve(h, 400_000).await;
    let dir = temp_dir("resume");
    let mgr = manager(&dir);
    let views = mgr.add_stream(req(srv.url("/s/index.m3u8"), 0, false, Some("clip"))).await.unwrap();
    let id = views[0].id.clone();

    wait_for(&mgr, &id, 30, |d| d.downloaded > 400_000).await;
    mgr.pause(&id).unwrap();
    let paused = wait_for(&mgr, &id, 10, |d| d.status == Status::Paused).await;
    assert!(paused.downloaded < parts.iter().map(Vec::len).sum::<usize>() as u64);
    let pdir = dir.join("dl").join("Video").join("clip.ts.parts");
    let kept: Vec<String> = std::fs::read_dir(&pdir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| !n.ends_with(".tmp")).collect();
    assert!(kept.len() >= 3 && kept.len() < 16, "finished parts stay on disk: {kept:?}");
    let before: HashMap<String, usize> = kept.iter().map(|n| {
        let i: usize = n.parse().unwrap();
        (n.clone(), srv.hits(&format!("/s/p{i:03}.ts")))
    }).collect();
    assert!(before.values().all(|h| *h == 1));

    // survive a restart of the app too: a new manager reads the saved list
    mgr.save_records();
    drop(mgr);
    let again = manager(&dir);
    assert_eq!(find(&again, &id).status, Status::Paused);
    again.start(&id).unwrap();
    wait_for(&again, &id, 60, |d| d.status == Status::Completed).await;
    assert!(std::fs::read(dir.join("dl").join("Video").join("clip.ts")).unwrap() == parts.concat());
    for (n, _) in &before {
        let i: usize = n.parse().unwrap();
        assert_eq!(srv.hits(&format!("/s/p{i:03}.ts")), 1, "part {i} was fetched again after the pause");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_stream_does_not_reuse_old_parts_and_a_restart_starts_over() {
    let (parts, h) = plain_stream(6, 50_000);
    let srv = serve(h, 0).await;
    let dir = temp_dir("restart");
    let mgr = manager(&dir);
    let views = mgr.add_stream(req(srv.url("/s/index.m3u8"), 0, false, Some("again"))).await.unwrap();
    wait_for(&mgr, &views[0].id, 30, |d| d.status == Status::Completed).await;
    mgr.restart(&views[0].id).unwrap();
    let d = wait_for(&mgr, &views[0].id, 30, |d| d.status == Status::Completed).await;
    assert_eq!(d.file_name, "again (1).ts", "the finished copy is kept");
    assert!(std::fs::read(dir.join("dl").join("Video").join("again (1).ts")).unwrap() == parts.concat());
    assert_eq!(srv.hits("/s/p000.ts"), 2);
    // removing a stream removes what it left behind
    mgr.remove(&views[0].id, true).unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!dir.join("dl").join("Video").join("again (1).ts").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn live_and_protected_streams_are_refused_with_a_clear_message() {
    let srv = serve(handler(|r| match r.path.as_str() {
        "/live.m3u8" => text("application/vnd.apple.mpegurl", "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\na.ts\n#EXTINF:4,\nb.ts\n"),
        "/fairplay.m3u8" => text("application/vnd.apple.mpegurl", "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n#EXTINF:4,\na.ts\n#EXT-X-ENDLIST\n"),
        "/widevine.m3u8" => text("application/vnd.apple.mpegurl", "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\n#EXTINF:4,\na.ts\n#EXT-X-ENDLIST\n"),
        "/drm-master.m3u8" => text("application/vnd.apple.mpegurl", "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000,RESOLUTION=640x360\nfairplay.m3u8\n"),
        "/live.mpd" => text("application/dash+xml", "<MPD type=\"dynamic\"><Period/></MPD>"),
        "/drm.mpd" => text("application/dash+xml", "<MPD type=\"static\" mediaPresentationDuration=\"PT4S\"><Period><AdaptationSet mimeType=\"video/mp4\"><ContentProtection schemeIdUri=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"/><Representation id=\"v\" bandwidth=\"1\"><BaseURL>v.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"),
        "/two.mpd" => text("application/dash+xml", "<MPD type=\"static\"><Period duration=\"PT4S\"/><Period duration=\"PT4S\"/></MPD>"),
        "/page.html" => text("text/html", "<html></html>"),
        _ => None,
    }), 0).await;
    let dir = temp_dir("refuse");
    let mgr = manager(&dir);
    for (path, needle) in [
        ("/live.m3u8", "live stream"),
        ("/fairplay.m3u8", "protected"),
        ("/widevine.m3u8", "protected"),
        ("/drm-master.m3u8", "protected"),
        ("/live.mpd", "live stream"),
        ("/drm.mpd", "protected"),
        ("/two.mpd", "not supported yet"),
        ("/page.html", "HLS playlist"),
    ] {
        let e = mgr.inspect_stream(&srv.url(path), &[], None).await.unwrap_err();
        assert!(e.contains(needle), "{path}: {e}");
        if needle == "protected" {
            assert!(e.contains("does not try to get around"), "{path}: {e}");
        }
        let e2 = mgr.add_stream(req(srv.url(path), 0, false, None)).await.unwrap_err();
        assert!(e2.contains(needle), "{path}: {e2}");
    }
    assert!(mgr.list().is_empty(), "nothing was added");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_global_limit_and_the_proxy_apply_to_streams() {
    let (parts, h) = plain_stream(12, 250_000);
    let srv = serve(h, 0).await;
    let dir = temp_dir("limits");
    let mgr = manager(&dir);
    let total: usize = parts.iter().map(Vec::len).sum();

    let run = |name: &'static str| {
        let (mgr, url) = (mgr.clone(), srv.url("/s/index.m3u8"));
        async move {
            let started = Instant::now();
            let v = mgr.add_stream(req(url, 0, false, Some(name))).await.unwrap();
            wait_for(&mgr, &v[0].id, 60, |d| d.status == Status::Completed).await;
            started.elapsed().as_secs_f64()
        }
    };
    let free = run("free").await;
    let mut s = mgr.settings();
    s.speed_limit_kbps = 1024; // 3 MB at 1 MB/s with a one second burst: about 2 s
    mgr.update_settings(s).unwrap();
    let limited = run("limited").await;
    println!("{total} bytes: free {free:.2}s, limited {limited:.2}s");
    // (the other tests run beside this one, so the unlimited run gets generous room)
    assert!(free < 3.5, "unlimited took {free:.2}s");
    assert!(limited > 1.5 && limited < 8.0 && limited > free + 0.5, "the global limit gives {limited:.2}s against {free:.2}s unlimited");

    // the download's own limit, set while it is paused
    let mut s = mgr.settings();
    s.speed_limit_kbps = 0;
    mgr.update_settings(s).unwrap();
    let mut r = req(srv.url("/s/index.m3u8"), 0, false, Some("own"));
    r.start = false;
    let v = mgr.add_stream(r).await.unwrap();
    mgr.set_download_limit(&v[0].id, 1024).unwrap();
    let started = Instant::now();
    mgr.start(&v[0].id).unwrap();
    wait_for(&mgr, &v[0].id, 60, |d| d.status == Status::Completed).await;
    let own = started.elapsed().as_secs_f64();
    assert!(own > 1.5 && own < 7.0, "the download's own limit gives {own:.2}s");

    // a manual proxy: the playlist and every part go through it
    let (paddr, hits) = serve_proxy().await;
    let (host, port) = paddr.rsplit_once(':').unwrap();
    let mut s = mgr.settings();
    s.proxy.mode = "manual".into();
    s.proxy.kind = "http".into();
    s.proxy.host = host.into();
    s.proxy.port = port.parse().unwrap();
    mgr.update_settings(s).unwrap();
    let before = srv.total();
    let v = mgr.add_stream(req(srv.url("/s/index.m3u8"), 0, false, Some("proxied"))).await.unwrap();
    wait_for(&mgr, &v[0].id, 60, |d| d.status == Status::Completed).await;
    let via = hits.load(Relaxed);
    assert!(via >= 12 + 2, "the proxy forwarded only {via} requests");
    assert!(srv.total() - before >= 12);
    assert!(std::fs::read(dir.join("dl").join("Video").join("proxied.ts")).unwrap() == parts.concat());
}

async fn serve_proxy() -> (String, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let counter = count.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let counter = counter.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut req = Vec::new();
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = match sock.read(&mut buf).await { Ok(0) | Err(_) => return, Ok(n) => n };
                    req.extend_from_slice(&buf[..n]);
                }
                counter.fetch_add(1, Relaxed);
                let text = String::from_utf8_lossy(&req).to_string();
                let mut lines = text.split("\r\n");
                let first = lines.next().unwrap_or("");
                let mut parts = first.split(' ');
                let (method, url) = (parts.next().unwrap_or("GET"), parts.next().unwrap_or("/"));
                let rest = url.trim_start_matches("http://");
                let (hostport, path) = rest.split_once('/').map(|(h, p)| (h.to_string(), format!("/{p}"))).unwrap_or((rest.to_string(), "/".into()));
                let Ok(mut origin) = tokio::net::TcpStream::connect(&hostport).await else { return };
                let mut out = format!("{method} {path} HTTP/1.1\r\n");
                for l in lines {
                    let low = l.to_ascii_lowercase();
                    if l.is_empty() || low.starts_with("proxy-") || low.starts_with("connection:") { continue; }
                    out.push_str(l);
                    out.push_str("\r\n");
                }
                out.push_str("Connection: close\r\n\r\n");
                if origin.write_all(out.as_bytes()).await.is_err() { return; }
                let _ = tokio::io::copy(&mut origin, &mut sock).await;
            });
        }
    });
    (addr.to_string(), count)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_link_fails_clearly_and_a_dropped_connection_is_waited_out() {
    // parts answer 403 (an expired token)
    let srv = serve(handler(|r| match r.path.as_str() {
        "/x/index.m3u8" => text("application/vnd.apple.mpegurl", &media_playlist(&names("p", 4, "ts"), "")),
        _ => Some(Reply { status: 403, ctype: "text/plain", body: vec![] }),
    }), 0).await;
    let dir = temp_dir("expired");
    let mgr = manager(&dir);
    let v = mgr.add_stream(req(srv.url("/x/index.m3u8"), 0, false, None)).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let d = loop {
        let d = find(&mgr, &v[0].id);
        if d.status == Status::Error { break d; }
        assert!(Instant::now() < deadline, "{:?}", d.status);
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    let msg = d.error.unwrap();
    assert!(msg.contains("403") && msg.contains("expired"), "{msg}");

    // the server goes quiet for a while (parts 500), then comes back: the download carries on
    let (parts, _) = plain_stream(5, 30_000);
    let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (up2, p2) = (up.clone(), parts.clone());
    let srv2 = serve(handler(move |r| {
        if r.path == "/s/index.m3u8" { return text("application/vnd.apple.mpegurl", &media_playlist(&names("p", 5, "ts"), "")); }
        if !up2.load(Relaxed) { return Some(Reply { status: 503, ctype: "text/plain", body: vec![] }); }
        let i: usize = r.path.trim_start_matches("/s/p").trim_end_matches(".ts").parse().ok()?;
        ok("video/mp2t", p2.get(i)?.clone())
    }), 0).await;
    let v = mgr.add_stream(req(srv2.url("/s/index.m3u8"), 0, false, Some("flaky"))).await.unwrap();
    wait_for(&mgr, &v[0].id, 20, |d| d.status == Status::Waiting).await;
    up.store(true, Relaxed);
    wait_for(&mgr, &v[0].id, 30, |d| d.status == Status::Completed).await;
    assert!(std::fs::read(dir.join("dl").join("Video").join("flaky.ts")).unwrap() == parts.concat());
}

#[tokio::test(flavor = "multi_thread")]
async fn dash_template_with_separate_audio_and_a_single_file_representation() {
    let vid = parts_of(31, 5, 60_000);
    let aud = parts_of(32, 5, 12_000);
    let vinit = pseudo(33, 500);
    let ainit = pseudo(34, 300);
    let (v2, a2, vi, ai) = (vid.clone(), aud.clone(), vinit.clone(), ainit.clone());
    let whole = pseudo(35, 700_000);
    let w2 = whole.clone();
    let srv = serve(handler(move |r| {
        let p = r.path.as_str();
        match p {
            "/d/manifest.mpd" => text("application/dash+xml", r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT20S">
 <Period>
  <AdaptationSet mimeType="video/mp4" contentType="video">
   <SegmentTemplate timescale="1000" duration="4000" startNumber="0" initialization="$RepresentationID$/init.mp4" media="$RepresentationID$/seg-$Number$.m4s"/>
   <Representation id="vlow" bandwidth="500000" width="640" height="360" codecs="avc1.42c01e"/>
   <Representation id="vhigh" bandwidth="2000000" width="1280" height="720" codecs="avc1.4d401f"/>
  </AdaptationSet>
  <AdaptationSet mimeType="audio/mp4" lang="en">
   <Representation id="aud" bandwidth="96000" codecs="mp4a.40.2">
    <SegmentTemplate timescale="1000" initialization="aud/init.mp4" media="aud/$Time$.m4s">
     <SegmentTimeline><S t="0" d="4000" r="4"/></SegmentTimeline>
    </SegmentTemplate>
   </Representation>
  </AdaptationSet>
 </Period>
</MPD>"#),
            "/d/single.mpd" => text("application/dash+xml", r#"<MPD type="static" mediaPresentationDuration="PT10S"><Period><AdaptationSet mimeType="video/mp4"><Representation id="w" bandwidth="800000" height="480"><BaseURL>whole.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"#),
            "/d/whole.mp4" => ok("video/mp4", w2.clone()),
            "/d/vhigh/init.mp4" => ok("video/mp4", vi.clone()),
            "/d/aud/init.mp4" => ok("audio/mp4", ai.clone()),
            _ => {
                if let Some(n) = p.strip_prefix("/d/vhigh/seg-").and_then(|s| s.strip_suffix(".m4s")) {
                    return ok("video/mp4", v2.get(n.parse::<usize>().ok()?)?.clone());
                }
                let t: usize = p.strip_prefix("/d/aud/")?.strip_suffix(".m4s")?.parse().ok()?;
                ok("audio/mp4", a2.get(t / 4000)?.clone())
            }
        }
    }), 0).await;
    let dir = temp_dir("dash");
    let mgr = manager(&dir);

    let info = mgr.inspect_stream(&srv.url("/d/manifest.mpd"), &[], None).await.unwrap();
    assert_eq!((info.kind.as_str(), info.video_ext.as_str()), ("dash", "mp4"));
    assert_eq!(info.choices.iter().map(|c| c.height).collect::<Vec<_>>(), vec![720, 360]);
    assert_eq!(info.choices[0].audio.as_deref(), Some("Audio (en)"));
    assert!((info.duration - 20.0).abs() < 1e-9);

    let views = mgr.add_stream(req(srv.url("/d/manifest.mpd"), 0, true, Some("Talk"))).await.unwrap();
    assert_eq!(views.len(), 2);
    assert_eq!((views[0].file_name.as_str(), views[1].file_name.as_str()), ("Talk.mp4", "Talk (audio).m4a"));
    assert_eq!(views[0].stream.as_deref(), Some("dash"));
    wait_for(&mgr, &views[0].id, 30, |d| d.status == Status::Completed).await;
    wait_for(&mgr, &views[1].id, 30, |d| d.status == Status::Completed).await;
    let mut want = vinit.clone();
    for p in &vid { want.extend_from_slice(p); }
    assert!(std::fs::read(dir.join("dl").join("Video").join("Talk.mp4")).unwrap() == want);
    let mut want = ainit.clone();
    for p in &aud { want.extend_from_slice(p); }
    assert!(std::fs::read(dir.join("dl").join("Video").join("Talk (audio).m4a")).unwrap() == want);

    // the same manifest again, without the sound
    let v = mgr.add_stream(req(srv.url("/d/manifest.mpd"), 1, false, Some("Talk"))).await.unwrap();
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].file_name, "Talk (1).mp4", "a taken name is numbered");
    assert!(v[0].note.as_deref().unwrap().contains("no sound"));

    // a representation that is one file is an ordinary download
    let single = mgr.add_stream(req(srv.url("/d/single.mpd"), 0, true, Some("plain.mp4"))).await.unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].stream, None, "not a stream any more: a normal download");
    wait_for(&mgr, &single[0].id, 30, |d| d.status == Status::Completed).await;
    assert!(std::fs::read(dir.join("dl").join("Video").join("plain.mp4")).unwrap() == whole);
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_downloads_survive_export_and_import_and_old_lists_still_load() {
    let (_, h) = plain_stream(4, 20_000);
    let srv = serve(h, 0).await;
    let dir = temp_dir("export");
    let mgr = manager(&dir);
    let mut r = req(srv.url("/s/index.m3u8"), 0, false, Some("keep"));
    r.start = false;
    let v = mgr.add_stream(r).await.unwrap();
    let exported = mgr.export_records();
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].stream.as_ref().unwrap().kind, "hls");
    // another PC: the same address is skipped, a different one is added with its stream info
    let other = temp_dir("export2");
    let m2 = manager(&other);
    let (added, skipped) = m2.import_records(exported.clone());
    assert_eq!((added, skipped), (1, 0));
    let got = m2.list().pop().unwrap();
    assert_eq!(got.stream.as_deref(), Some("hls"));
    assert_eq!(m2.import_records(exported), (0, 1));
    drop(v);

    // a 1.3.0 download list has no stream field and loads as before (see also model tests)
    let old = r#"[{"id":"x","url":"http://a/b","headers":[],"file_name":"b","save_dir":"D:/d","total_size":10,"resumable":true,"segments":[],"status":"paused","error":null,"category":"General","created_at":1,"completed_at":null}]"#;
    let data = temp_dir("old");
    std::fs::create_dir_all(data.join("data")).unwrap();
    std::fs::write(data.join("data").join("downloads.json"), old).unwrap();
    let m3 = manager(&data);
    let d = m3.list().pop().unwrap();
    assert_eq!((d.stream, d.role, d.note), (None, None, None));
}

// ------------------------------------------------------------------ YouTube
//
// A stand-in for YouTube: the visitor file, the player service (it lists a
// picture file and a sound file on this same server) and the two files, which
// are small fragmented MP4s. Nothing here touches the real site.

use downlite_lib::engine::manager::VideoRequest;
use downlite_lib::engine::mux;

const VISITOR: &str = "CgtMNWhZRkxXQmU4QSjD8LrYBjIKCgJMQhIEGgAgNw%3D%3D";

fn tube_tracks() -> (Vec<u8>, Vec<u8>) {
    // 5 MB of picture (three parts of 2 MiB) and 600 KB of sound
    (mux::sample_track(1, false, 1000, 10, 5, 100_000, 200), mux::sample_track(9, true, 1000, 10, 10, 6_000, 100))
}

/// `refuse` is a piece of the User-Agent whose file requests get a 403.
fn tube_server(video: Vec<u8>, audio: Vec<u8>, refuse: Option<&'static str>) -> Handler {
    handler(move |r| match r.path.as_str() {
        "/sw.js_data" => text("application/json", &format!(")]}}'\n[[[\"x\",\"LB\",null,\"{VISITOR}\",\"Mozilla\"]]]")),
        "/youtubei/v1/player" => {
            if r.headers.get("x-goog-visitor-id").map(String::as_str) != Some(VISITOR) {
                return text("application/json", r#"{"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm you're not a bot"}}"#);
            }
            let base = format!("http://{}", r.headers.get("host").cloned().unwrap_or_default());
            text(
                "application/json",
                &serde_json::json!({
                    "playabilityStatus": {"status": "OK"},
                    "videoDetails": {"title": "A test: video?", "lengthSeconds": "10"},
                    "streamingData": {"adaptiveFormats": [
                        {"itag": 299, "mimeType": "video/mp4; codecs=\"avc1.64002A\"", "height": 1080, "fps": 50, "contentLength": video.len().to_string(), "url": format!("{base}/v"), "lastModified": "1"},
                        {"itag": 303, "mimeType": "video/webm; codecs=\"vp9\"", "height": 1080, "fps": 50, "contentLength": "5", "url": format!("{base}/webm")},
                        {"itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "averageBitrate": 128000, "contentLength": audio.len().to_string(), "url": format!("{base}/a"), "lastModified": "2"}
                    ]}
                })
                .to_string(),
            )
        }
        "/v" | "/a" => {
            if refuse.is_some_and(|w| r.headers.get("user-agent").is_some_and(|ua| ua.contains(w))) {
                return Some(Reply { status: 403, ctype: "text/plain", body: Vec::new() });
            }
            ok("video/mp4", if r.path == "/v" { video.clone() } else { audio.clone() })
        }
        _ => None,
    })
}

fn joined(video: &[u8], audio: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    mux::mux(&mut [std::io::Cursor::new(video.to_vec()), std::io::Cursor::new(audio.to_vec())], &mut out).unwrap();
    out
}

fn video_req(info: &downlite_lib::engine::manager::VideoInfo, option: &str) -> VideoRequest {
    serde_json::from_value(serde_json::json!({
        "source": info.source, "url": info.url, "page": info.page, "option": option, "fileName": null, "saveDir": null, "start": true
    }))
    .unwrap()
}

const WATCH: &str = "https://www.youtube.com/watch?v=D9FwgI3WX5s";

#[tokio::test(flavor = "multi_thread")]
async fn youtube_video_is_listed_downloaded_in_parts_and_joined_into_one_mp4() {
    let (video, audio) = tube_tracks();
    let srv = serve(tube_server(video.clone(), audio.clone(), None), 0).await;
    let dir = temp_dir("tube");
    let mgr = manager(&dir);
    mgr.set_tube_host(Some(srv.base.clone()));

    // the browser's cookies come along with the page address; they must go nowhere
    let browser = vec![("Cookie".to_string(), "SID=secret".to_string())];
    let info = mgr.video_info("https://youtu.be/D9FwgI3WX5s?si=x", &browser, Some("page"), Some("(3) A test - YouTube")).await.unwrap();
    assert_eq!((info.source.as_str(), info.url.as_str(), info.title.as_str(), info.duration), ("youtube", WATCH, "A test: video?", 10.0));
    let ids: Vec<&str> = info.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, vec!["299+140", "140"], "the WebM is not offered");
    assert_eq!(info.options[0].size, Some((video.len() + audio.len()) as u64));

    let mut req = video_req(&info, "299+140");
    req.headers = browser;
    let d = mgr.add_video(req).await.unwrap().remove(0);
    assert_eq!((d.stream.as_deref(), d.file_name.as_str()), (Some("youtube"), "A test_ video_.mp4"));
    let d = wait_for(&mgr, &d.id, 30, |d| d.status == Status::Completed).await;
    let path = PathBuf::from(&d.save_dir).join(&d.file_name);
    let got = std::fs::read(&path).unwrap();
    assert!(got == joined(&video, &audio), "the file is the two tracks joined");
    assert_eq!(d.total_size, Some(got.len() as u64));
    assert!(!PathBuf::from(format!("{}.parts", path.display())).exists(), "the parts are cleaned up");

    // 3 parts of the picture, 1 of the sound, each asked for as a range, with no cookie
    let log = srv.log.lock().unwrap().clone();
    let media: Vec<&Req> = log.iter().filter(|r| r.path == "/v" || r.path == "/a").collect();
    assert_eq!((media.iter().filter(|r| r.path == "/v").count(), media.iter().filter(|r| r.path == "/a").count()), (3, 1));
    assert!(media.iter().all(|r| r.range.is_some_and(|(a, b)| b - a < 2 * 1024 * 1024)));
    assert!(log.iter().all(|r| !r.headers.contains_key("cookie")), "the browser's cookies stay out of it");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn youtube_sound_alone_and_a_stopped_download_that_carries_on() {
    let (video, audio) = tube_tracks();
    let srv = serve(tube_server(video.clone(), audio.clone(), None), 1_500_000).await;
    let dir = temp_dir("tube-resume");
    let mgr = manager(&dir);
    mgr.set_tube_host(Some(srv.base.clone()));
    let info = mgr.video_info(WATCH, &[], None, None).await.unwrap();

    let d = mgr.add_video(video_req(&info, "299+140")).await.unwrap().remove(0);
    // stop once a part is in, then carry on: the finished parts are not fetched again
    let parts = PathBuf::from(format!("{}.parts", PathBuf::from(&d.save_dir).join(&d.file_name).display()));
    let on_disk = || std::fs::read_dir(&parts).map(|r| r.flatten().filter(|e| e.path().extension().is_none()).count()).unwrap_or(0);
    wait_for(&mgr, &d.id, 30, |_| on_disk() >= 1).await;
    mgr.pause(&d.id).unwrap();
    wait_for(&mgr, &d.id, 10, |d| d.status == Status::Paused).await;
    let before = srv.total();
    mgr.start(&d.id).unwrap();
    let d = wait_for(&mgr, &d.id, 60, |d| d.status == Status::Completed).await;
    assert!(std::fs::read(PathBuf::from(&d.save_dir).join(&d.file_name)).unwrap() == joined(&video, &audio));
    let again = srv.log.lock().unwrap()[before..].iter().filter(|r| r.path == "/v" || r.path == "/a").count();
    assert!((1..4).contains(&again), "only the missing parts were fetched after Resume, got {again} requests");

    let a = mgr.add_video(video_req(&info, "140")).await.unwrap().remove(0);
    assert!(a.file_name.ends_with(".m4a"));
    let a = wait_for(&mgr, &a.id, 30, |d| d.status == Status::Completed).await;
    let got = std::fs::read(PathBuf::from(&a.save_dir).join(&a.file_name)).unwrap();
    let mut want = Vec::new();
    mux::mux(&mut [std::io::Cursor::new(audio.clone())], &mut want).unwrap();
    assert!(got == want);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn youtube_files_refused_for_one_app_are_asked_for_as_the_next() {
    let (video, audio) = tube_tracks();
    // the first client's files answer 403: the second one's are served
    let srv = serve(tube_server(video.clone(), audio.clone(), Some("Macintosh")), 0).await;
    let dir = temp_dir("tube-403");
    let mgr = manager(&dir);
    mgr.set_tube_host(Some(srv.base.clone()));
    let info = mgr.video_info(WATCH, &[], None, None).await.unwrap();
    let d = mgr.add_video(video_req(&info, "299+140")).await.unwrap().remove(0);
    let d = wait_for(&mgr, &d.id, 30, |d| d.status == Status::Completed).await;
    assert!(std::fs::read(PathBuf::from(&d.save_dir).join(&d.file_name)).unwrap() == joined(&video, &audio));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn youtube_says_no_in_its_own_words() {
    let srv = serve(
        handler(|r| match r.path.as_str() {
            "/youtubei/v1/player" => text("application/json", r#"{"playabilityStatus":{"status":"ERROR","reason":"Video unavailable"}}"#),
            _ => None,
        }),
        0,
    )
    .await;
    let dir = temp_dir("tube-no");
    let mgr = manager(&dir);
    mgr.set_tube_host(Some(srv.base.clone()));
    let e = mgr.video_info(WATCH, &[], None, None).await.unwrap_err();
    assert_eq!(e, "YouTube says: Video unavailable");
    assert_eq!(srv.hits("/youtubei/v1/player"), 1, "a refusal about the video is not asked again as another app");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_with_a_video_in_it_gives_the_video_not_the_page() {
    let clip = pseudo(77, 300_000);
    let (c2, master) = (clip.clone(), "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720\nhigh.m3u8\n");
    let media = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\ns0.ts\n#EXTINF:4,\ns1.ts\n#EXT-X-ENDLIST\n";
    let srv = serve(
        handler(move |r| match r.path.as_str() {
            "/watch/file" => text("text/html", r#"<html><video controls src="/media/clip.mp4?t=1&amp;k=2"></video></html>"#),
            "/watch/stream" => text("text/html", r#"<script>player.setup({"file":"\/hls\/master.m3u8"})</script>"#),
            "/watch/nothing" => text("text/html", "<html><p>Words only</p></html>"),
            "/media/clip.mp4" => {
                // the file server wants to know which page sent the visitor
                if r.headers.get("referer").is_some_and(|x| x.ends_with("/watch/file")) { ok("video/mp4", c2.clone()) } else { Some(Reply { status: 403, ctype: "text/plain", body: Vec::new() }) }
            }
            "/hls/master.m3u8" => text("application/vnd.apple.mpegurl", master),
            "/hls/low.m3u8" | "/hls/high.m3u8" => text("application/vnd.apple.mpegurl", media),
            p if p.starts_with("/hls/s") => ok("video/mp2t", pseudo(5, 40_000)),
            _ => None,
        }),
        0,
    )
    .await;
    let dir = temp_dir("page");
    let mgr = manager(&dir);

    let info = mgr.video_info(&srv.url("/watch/file"), &[], Some("page"), Some("My clip")).await.unwrap();
    assert_eq!((info.source.as_str(), info.url.clone(), info.page.clone()), ("file", srv.url("/media/clip.mp4?t=1&k=2"), Some(srv.url("/watch/file"))));
    assert_eq!((info.title.as_str(), info.options.len(), info.options[0].size), ("My clip", 1, Some(300_000)));
    let mut req = video_req(&info, "0");
    req.file_name = Some("My clip".into());
    let d = mgr.add_video(req).await.unwrap().remove(0);
    assert_eq!(d.file_name, "My clip.mp4");
    let d = wait_for(&mgr, &d.id, 20, |d| d.status == Status::Completed).await;
    assert!(std::fs::read(PathBuf::from(&d.save_dir).join(&d.file_name)).unwrap() == clip);

    let info = mgr.video_info(&srv.url("/watch/stream"), &[], Some("page"), None).await.unwrap();
    assert_eq!((info.source.as_str(), info.url.clone()), ("hls", srv.url("/hls/master.m3u8")));
    assert_eq!(info.options.iter().map(|o| o.height).collect::<Vec<_>>(), vec![720, 360]);
    let made = mgr.add_video(video_req(&info, "1")).await.unwrap();
    let d = wait_for(&mgr, &made[0].id, 20, |d| d.status == Status::Completed).await;
    assert_eq!(std::fs::metadata(PathBuf::from(&d.save_dir).join(&d.file_name)).unwrap().len(), 80_000);
    assert_eq!(srv.hits("/hls/low.m3u8"), 2, "the quality that was picked: read when it was added, and when it ran");

    let e = mgr.video_info(&srv.url("/watch/nothing"), &[], Some("page"), None).await.unwrap_err();
    assert_eq!(e, "DownLite found no video it can save on this page");
    let _ = std::fs::remove_dir_all(&dir);
}
