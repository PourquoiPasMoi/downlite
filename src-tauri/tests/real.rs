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

/// A real YouTube video in its smallest quality: listed, downloaded in parts,
/// joined into one MP4. DOWNLITE_VIDEO chooses another video.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn real_youtube() {
    use downlite_lib::engine::manager::VideoRequest;
    let url = std::env::var("DOWNLITE_VIDEO").unwrap_or("https://www.youtube.com/watch?v=D9FwgI3WX5s".into());
    let dir = std::env::temp_dir().join("downlite-real-yt");
    let _ = std::fs::remove_dir_all(&dir);
    let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
    let t = Instant::now();
    let info = mgr.video_info(&url, &[], Some("page"), None).await.unwrap();
    println!("{} · {}s · listed in {:.1}s", info.title, info.duration, t.elapsed().as_secs_f64());
    for o in &info.options {
        println!("  {:10} {:22} {:>12?} {}", o.label, o.detail, o.size, o.id);
    }
    let pick = info.options.iter().filter(|o| !o.audio_only).last().unwrap();
    let req: VideoRequest = serde_json::from_value(serde_json::json!({
        "source": info.source, "url": info.url, "option": pick.id, "fileName": null, "saveDir": null, "start": true
    })).unwrap();
    let d = mgr.add_video(req).await.unwrap().remove(0);
    let t = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let v = mgr.list().into_iter().find(|x| x.id == d.id).unwrap();
        println!("{:?} {}/{:?} conns={} speed={}K/s err={:?}", v.status, v.downloaded, v.total_size, v.connections, v.speed / 1024, v.error);
        if v.status == Status::Completed || v.status == Status::Error || t.elapsed() > Duration::from_secs(600) {
            println!("{} in {}", v.file_name, v.save_dir);
            assert_eq!(v.status, Status::Completed);
            break;
        }
    }
}
