//! Link grabbing against a local "file host": a page with a download button
//! whose script opens an address that works for a while, and a page that
//! lists several of those pages.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use downlite_lib::engine::model::{DownloadView, Status};
use downlite_lib::engine::DownloadManager;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn test_data(len: usize, seed: u32) -> Arc<Vec<u8>> {
    let mut x: u32 = seed;
    Arc::new((0..len).map(|_| { x = x.wrapping_mul(1103515245).wrapping_add(12345); (x >> 16) as u8 }).collect())
}

struct Host {
    addr: std::net::SocketAddr,
    /// The download addresses that still work.
    valid: Mutex<HashSet<u64>>,
    next: AtomicU64,
    pages_read: AtomicU64,
}

impl Host {
    /// The page of file `n`, as a person would paste it.
    fn page(&self, n: u32) -> String {
        format!("http://{}/f/{n}#Game.part{n:02}.rar", self.addr)
    }
    /// A page on "another site" that links to the pages of three files.
    fn list(&self) -> String {
        format!("http://localhost:{}/list", self.addr.port())
    }
    fn direct(&self) -> String {
        format!("http://{}/static/tool.zip", self.addr)
    }
}

fn data_of(n: u32) -> Arc<Vec<u8>> {
    test_data(700 * 1024 + n as usize * 1000, n)
}

async fn host() -> Arc<Host> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = Arc::new(Host {
        addr: listener.local_addr().unwrap(),
        valid: Mutex::new(HashSet::new()),
        next: AtomicU64::new(1),
        pages_read: AtomicU64::new(0),
    });
    let h = host.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let h = h.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut req = Vec::new();
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = match sock.read(&mut buf).await { Ok(0) | Err(_) => return, Ok(n) => n };
                    req.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&req).to_string();
                let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
                let lower = text.to_lowercase();
                let header = |name: &str| lower.lines().find_map(|l| l.strip_prefix(name)).map(|v| v.trim().to_string());
                let html = |body: String| format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let refuse = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();

                if path == "/list" {
                    let a = h.addr;
                    let mut body = format!("<html><title>Game</title><nav><a href=\"/\">Home</a><a href=\"/faq\">FAQ</a></nav>");
                    for n in 1..=3 {
                        body.push_str(&format!("<a href=\"http://{a}/f/{n}#Game.part{n:02}.rar\">Part {n}</a>\n"));
                    }
                    body.push_str("<a href=\"https://twitter.com/site\">Follow us</a></html>");
                    let _ = sock.write_all(html(body).as_bytes()).await;
                    return;
                }
                if let Some(n) = path.strip_prefix("/f/") {
                    h.pages_read.fetch_add(1, Ordering::SeqCst);
                    let token = h.next.fetch_add(1, Ordering::SeqCst);
                    h.valid.lock().unwrap().insert(token);
                    let body = format!(
                        "<html><head><title>Game.part0{n}.rar</title></head><body>\n\
                         <a href=\"#\" class=\"link-button\" onclick=\"download()\">DOWNLOAD</a>\n\
                         <span>Size: 0.7MB | Downloads: 418157</span>\n\
                         <script>function download() {{\n  window.open(\"http://{}/dl/{n}?t={token}\")\n}}</script></body></html>",
                        h.addr
                    );
                    let _ = sock.write_all(html(body).as_bytes()).await;
                    return;
                }
                let (data, name) = if let Some(rest) = path.strip_prefix("/dl/") {
                    let (n, token) = rest.split_once("?t=").unwrap();
                    let ok = h.valid.lock().unwrap().contains(&token.parse().unwrap());
                    // like a real host: no address without coming from the page
                    if !ok || !header("referer:").is_some_and(|r| r.contains("/f/")) {
                        let _ = sock.write_all(refuse.as_bytes()).await;
                        return;
                    }
                    let n: u32 = n.parse().unwrap();
                    (data_of(n), format!("Game.part{n:02}.rar"))
                } else if path == "/static/tool.zip" {
                    (data_of(9), "tool.zip".to_string())
                } else {
                    let _ = sock.write_all(html("<html><a href=\"/\">nothing here</a></html>".into()).as_bytes()).await;
                    return;
                };
                let total = data.len();
                let (status, start, end, extra) = match header("range: bytes=") {
                    Some(r) => {
                        let (a, b) = r.split_once('-').unwrap();
                        let a: usize = a.parse().unwrap();
                        let b: usize = if b.is_empty() { total - 1 } else { b.parse::<usize>().unwrap().min(total - 1) };
                        ("206 Partial Content", a, b + 1, format!("Content-Range: bytes {a}-{b}/{total}\r\nAccept-Ranges: bytes\r\n"))
                    }
                    None => ("200 OK", 0, total, String::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\
                     Content-Disposition: attachment; filename=\"{name}\"\r\n{extra}Connection: close\r\n\r\n",
                    end - start
                );
                if sock.write_all(head.as_bytes()).await.is_err() { return; }
                let _ = sock.write_all(&data[start..end]).await;
            });
        }
    });
    host
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("downlite-test-grab-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn manager(dir: &PathBuf) -> Arc<DownloadManager> {
    DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"))
}

async fn finished(mgr: &DownloadManager, id: &str) -> DownloadView {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let d = mgr.list().into_iter().find(|d| d.id == id).unwrap();
        if d.status == Status::Completed { return d; }
        assert!(d.status != Status::Error, "download failed: {:?}", d.error);
        assert!(Instant::now() < deadline, "timed out: {:?} {}/{:?}", d.status, d.downloaded, d.total_size);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_file_behind_a_download_button() {
    let h = host().await;
    let dir = temp_dir("button");
    let mgr = manager(&dir);

    let g = mgr.grab(&h.page(2), &[], true).await.unwrap();
    let f = g.file.expect("the button's file");
    assert!(f.url.contains("/dl/2?t="), "{}", f.url);
    assert_eq!(f.page.as_deref(), Some(h.page(2).as_str()));
    assert_eq!((f.file_name.as_str(), f.total_size, f.resumable), ("Game.part02.rar", Some(data_of(2).len() as u64), true));
    assert_eq!(f.category, "Compressed");
    assert_eq!(g.title, "Game.part02.rar");

    let made = mgr.add_grabbed(vec![f], Some(dir.join("one").to_string_lossy().to_string()), vec![], true);
    let done = finished(&mgr, &made[0].id).await;
    assert_eq!(done.file_name, "Game.part02.rar");
    assert!(std::fs::read(dir.join("one").join("Game.part02.rar")).unwrap() == *data_of(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_that_expired_is_read_from_the_page_again() {
    let h = host().await;
    let dir = temp_dir("expired");
    let mgr = manager(&dir);

    let f = mgr.grab(&h.page(1), &[], false).await.unwrap().file.unwrap();
    let first = f.url.clone();
    let made = mgr.add_grabbed(vec![f], None, vec![], false);
    assert_eq!(made[0].status, Status::Paused);

    // "Download later", and later the host no longer knows the address
    h.valid.lock().unwrap().clear();
    let pages = h.pages_read.load(Ordering::SeqCst);
    mgr.start(&made[0].id).unwrap();
    let done = finished(&mgr, &made[0].id).await;
    assert_ne!(done.url, first);
    assert!(h.pages_read.load(Ordering::SeqCst) > pages);
    assert!(std::fs::read(dir.join("dl").join("Compressed").join("Game.part01.rar")).unwrap() == *data_of(1));

    // the page is kept with the download across a restart of the app
    mgr.save_records();
    let saved = std::fs::read_to_string(dir.join("data").join("downloads.json")).unwrap();
    assert!(saved.contains("\"page\""), "{saved}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_lists_pages() {
    let h = host().await;
    let dir = temp_dir("list");
    let mgr = manager(&dir);

    let g = mgr.grab(&h.list(), &[], true).await.unwrap();
    assert!(g.file.is_none());
    assert_eq!(g.links, [h.page(1), h.page(2), h.page(3)]);
    // without following, a page with no button is just that
    let g = mgr.grab(&h.list(), &[], false).await.unwrap();
    assert!(g.file.is_none() && g.links.is_empty());

    // every link of the list leads to its file, added in the order of the list
    let mut files = Vec::new();
    for l in [h.page(1), h.page(2), h.page(3)] {
        files.push(mgr.grab(&l, &[], false).await.unwrap().file.unwrap());
    }
    let made = mgr.add_grabbed(files, None, vec![], true);
    assert!(made.windows(2).all(|w| w[0].created_at < w[1].created_at));
    for (i, d) in made.iter().enumerate() {
        let done = finished(&mgr, &d.id).await;
        assert_eq!(done.file_name, format!("Game.part{:02}.rar", i + 1));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_file_address_is_the_file() {
    let h = host().await;
    let dir = temp_dir("plain");
    let mgr = manager(&dir);
    let g = mgr.grab(&h.direct(), &[], true).await.unwrap();
    let f = g.file.unwrap();
    assert_eq!((f.url.as_str(), f.page.clone(), f.file_name.as_str()), (h.direct().as_str(), None, "tool.zip"));
    // an address that is neither a file nor a page with a button
    let none = mgr.grab(&format!("http://{}/about", h.addr), &[], true).await.unwrap();
    assert!(none.file.is_none() && none.links.is_empty());
}
