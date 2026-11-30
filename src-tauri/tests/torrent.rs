//! The torrent engine end to end, offline: one session seeds a file it
//! created a .torrent for, a second session downloads it over loopback.

use std::time::{Duration, Instant};

use librqbit::spawn_utils::BlockingSpawner;
use librqbit::{
    create_torrent, AddTorrent, AddTorrentOptions, CreateTorrentOptions, ListenerMode, ListenerOptions, Session,
    SessionOptions,
};

fn opts(listen: bool) -> SessionOptions {
    SessionOptions {
        dht: None,
        disable_local_service_discovery: true,
        listen: listen.then(|| ListenerOptions {
            mode: ListenerMode::TcpOnly,
            listen_addr: (std::net::Ipv4Addr::LOCALHOST, 0).into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_over_loopback() {
    let base = std::env::temp_dir().join(format!("downlite-torrent-{}", std::process::id()));
    let (seed_dir, leech_dir) = (base.join("seed"), base.join("leech"));
    std::fs::create_dir_all(&seed_dir).unwrap();
    std::fs::create_dir_all(&leech_dir).unwrap();
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    let file = seed_dir.join("sample.bin");
    std::fs::write(&file, &data).unwrap();

    let made = create_torrent(
        &file,
        CreateTorrentOptions { name: None, trackers: vec![], piece_length: Some(256 * 1024) },
        &BlockingSpawner::new(2),
    )
    .await
    .unwrap();
    let bytes = made.as_bytes().unwrap();

    let seeder = Session::new_with_opts(seed_dir.clone(), opts(true)).await.unwrap();
    let seeding = seeder
        .add_torrent(
            AddTorrent::from_bytes(bytes.clone()),
            Some(AddTorrentOptions { overwrite: true, output_folder: Some(seed_dir.to_string_lossy().into()), ..Default::default() }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    let t0 = Instant::now();
    while !seeding.stats().finished {
        assert!(t0.elapsed() < Duration::from_secs(20), "seeder never verified its file");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let port = seeder.listen_addr().expect("seeder listens").port();

    let leecher = Session::new_with_opts(leech_dir.clone(), opts(false)).await.unwrap();
    let leeching = leecher
        .add_torrent(
            AddTorrent::from_bytes(bytes),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(leech_dir.to_string_lossy().into()),
                initial_peers: Some(vec![(std::net::Ipv4Addr::LOCALHOST, port).into()]),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    let t0 = Instant::now();
    while !leeching.stats().finished {
        assert!(t0.elapsed() < Duration::from_secs(60), "download did not finish: {}", leeching.stats());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let got = std::fs::read(leech_dir.join("sample.bin")).unwrap();
    assert!(got == data, "downloaded file differs");
    let _ = std::fs::remove_dir_all(&base);
}

/// Only the picked files are downloaded, and a picked file can be read in order
/// through the same reader the Play button serves over HTTP.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn picked_files_and_streaming() {
    use tokio::io::AsyncReadExt;
    let base = std::env::temp_dir().join(format!("downlite-pick-{}", std::process::id()));
    let (seed_dir, leech_dir) = (base.join("seed").join("Pack"), base.join("leech"));
    std::fs::create_dir_all(&seed_dir).unwrap();
    std::fs::create_dir_all(&leech_dir).unwrap();
    let a: Vec<u8> = (0..1_500_000u32).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8).collect();
    let b: Vec<u8> = (0..1_000_000u32).map(|i| (i.wrapping_mul(40503) >> 3) as u8).collect();
    std::fs::write(seed_dir.join("a.bin"), &a).unwrap();
    std::fs::write(seed_dir.join("b.bin"), &b).unwrap();
    let made = create_torrent(
        &seed_dir,
        CreateTorrentOptions { name: Some("Pack"), trackers: vec![], piece_length: Some(256 * 1024) },
        &BlockingSpawner::new(2),
    )
    .await
    .unwrap();
    let bytes = made.as_bytes().unwrap();

    let seeder = Session::new_with_opts(base.join("seed"), opts(true)).await.unwrap();
    let seeding = seeder
        .add_torrent(
            AddTorrent::from_bytes(bytes.clone()),
            Some(AddTorrentOptions { overwrite: true, output_folder: Some(seed_dir.to_string_lossy().into()), ..Default::default() }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    let t0 = Instant::now();
    while !seeding.stats().finished {
        assert!(t0.elapsed() < Duration::from_secs(20), "seeder never verified its files");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let port = seeder.listen_addr().expect("seeder listens").port();

    let leecher = Session::new_with_opts(leech_dir.clone(), opts(false)).await.unwrap();
    let handle = leecher
        .add_torrent(
            AddTorrent::from_bytes(bytes),
            Some(AddTorrentOptions {
                overwrite: true,
                only_files: Some(vec![1]), // b.bin only
                output_folder: Some(leech_dir.to_string_lossy().into()),
                initial_peers: Some(vec![(std::net::Ipv4Addr::LOCALHOST, port).into()]),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    // read b.bin in order while it downloads
    let mut stream = handle.clone().stream(1).await.unwrap();
    let mut got = Vec::new();
    tokio::time::timeout(Duration::from_secs(60), stream.read_to_end(&mut got)).await.expect("stream stalled").unwrap();
    assert!(got == b, "streamed file differs");
    let t0 = Instant::now();
    while !handle.stats().finished {
        assert!(t0.elapsed() < Duration::from_secs(30), "selection never finished: {}", handle.stats());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(handle.only_files(), Some(vec![1]));
    // the skipped file holds nothing but the bytes that share a piece with b.bin
    let skipped = std::fs::metadata(leech_dir.join("a.bin")).map(|m| m.len()).unwrap_or(0);
    let on_disk = std::fs::read(leech_dir.join("a.bin")).unwrap_or_default();
    assert!(on_disk.len() as u64 == skipped);
    assert!(on_disk.iter().filter(|&&x| x != 0).count() < 262_144, "skipped file was downloaded");
    let _ = std::fs::remove_dir_all(&base);
}

/// Manual helper: `SEED_DIR=... cargo test --test torrent seed_for_manual_testing -- --ignored --nocapture`
/// seeds a generated file for a few minutes, found over local peer discovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn seed_for_manual_testing() {
    let dir = std::path::PathBuf::from(std::env::var("SEED_DIR").expect("SEED_DIR"));
    let content = dir.join("content");
    std::fs::create_dir_all(content.join("Sample Pack")).unwrap();
    for (i, size) in [6_000_000usize, 2_500_000, 900_000].into_iter().enumerate() {
        let data: Vec<u8> = (0..size).map(|j| ((j * 31 + i * 7) % 251) as u8).collect();
        std::fs::write(content.join("Sample Pack").join(format!("part-{}.bin", i + 1)), data).unwrap();
    }
    // a playable file: 44 s of a slowly rising tone, 16-bit mono WAV
    {
        let (rate, secs) = (44_100u32, 44u32);
        let n = (rate * secs) as usize;
        let mut wav = Vec::with_capacity(44 + n * 2);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((36 + n * 2) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&((n * 2) as u32).to_le_bytes());
        let mut phase = 0f64;
        for i in 0..n {
            let freq = 220.0 + 220.0 * (i as f64 / n as f64);
            phase += 2.0 * std::f64::consts::PI * freq / rate as f64;
            wav.extend_from_slice(&((phase.sin() * 9000.0) as i16).to_le_bytes());
        }
        std::fs::write(content.join("Sample Pack").join("clip.wav"), wav).unwrap();
    }
    let made = create_torrent(
        &content.join("Sample Pack"),
        CreateTorrentOptions { name: Some("Sample Pack"), trackers: vec![], piece_length: Some(256 * 1024) },
        &BlockingSpawner::new(2),
    )
    .await
    .unwrap();
    let bytes = made.as_bytes().unwrap();
    std::fs::write(dir.join("Sample Pack.torrent"), &bytes).unwrap();
    let session = Session::new_with_opts(
        content.clone(),
        SessionOptions {
            dht: None,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (std::net::Ipv4Addr::UNSPECIFIED, 0).into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let h = session
        .add_torrent(
            AddTorrent::from_bytes(bytes),
            Some(AddTorrentOptions { overwrite: true, output_folder: Some(content.join("Sample Pack").to_string_lossy().into()), ..Default::default() }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    println!("seeding {} on port {:?}", h.info_hash().as_string(), session.listen_addr());
    std::fs::write(dir.join("port.txt"), session.listen_addr().unwrap().port().to_string()).unwrap();
    std::fs::write(dir.join("hash.txt"), h.info_hash().as_string()).unwrap();
    tokio::time::sleep(Duration::from_secs(600)).await;
}

/// Manual helper: downloads "Sample Pack.torrent" from SEED_DIR into SEED_DIR\leech over local
/// peer discovery and prints the speed, to see what another peer gets from the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn leech_for_manual_testing() {
    let dir = std::path::PathBuf::from(std::env::var("SEED_DIR").expect("SEED_DIR"));
    let out = dir.join("leech");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let bytes = std::fs::read(dir.join("Sample Pack.torrent")).unwrap();
    let session = Session::new_with_opts(
        out.clone(),
        SessionOptions {
            dht: None,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (std::net::Ipv4Addr::UNSPECIFIED, 0).into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let h = session
        .add_torrent(
            AddTorrent::from_bytes(bytes),
            Some(AddTorrentOptions { overwrite: true, output_folder: Some(out.to_string_lossy().into()), ..Default::default() }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    let t0 = Instant::now();
    while !h.stats().finished && t0.elapsed() < Duration::from_secs(300) {
        println!("{:>4}s {}", t0.elapsed().as_secs(), h.stats());
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    println!("leech ended after {}s: {}", t0.elapsed().as_secs(), h.stats());
}
