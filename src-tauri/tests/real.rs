//! Manual check against a real server: cargo test --test real -- --ignored --nocapture
use std::time::{Duration, Instant};
use downlite_lib::engine::DownloadManager;
use downlite_lib::engine::model::{DownloadView, Status};

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn real_pause() {
    let url = std::env::var("DOWNLITE_URL").unwrap_or("https://cdimage.kali.org/kali-2026.3/kali-linux-2026.3-installer-amd64.iso".into());
    let dir = std::env::temp_dir().join("downlite-real");
    let _ = std::fs::remove_dir_all(&dir);
    let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    let d = mgr.add(url, None, None, true, vec![]).await.unwrap();
    for _ in 0..15 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let v = mgr.list().into_iter().find(|x| x.id == d.id).unwrap();
        let segs: Vec<String> = v.segments.iter().map(|s| format!("{}K", s.downloaded / 1024)).collect();
        println!("{:?} conns={} speed={}K/s segs={:?} err={:?}", v.status, v.connections, v.speed / 1024, segs, v.error);
    }
    let t = Instant::now();
    mgr.pause(&d.id).unwrap();
    loop {
        let v = mgr.list().into_iter().find(|x| x.id == d.id).unwrap();
        if v.status == Status::Paused { println!("paused after {:.2}s", t.elapsed().as_secs_f64()); break; }
        if t.elapsed() > Duration::from_secs(60) { println!("STILL NOT PAUSED after 60s: {:?}", v.status); break; }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}
