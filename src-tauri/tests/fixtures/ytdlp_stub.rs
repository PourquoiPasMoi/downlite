// A stand-in for yt-dlp.exe, used by tests/ytdlp.rs (compiled there with rustc).
// It answers --version and -J with recorded-style output, and "downloads" a
// generated file with the progress lines yt-dlp prints, keeping a .part file
// and carrying on from it, like --continue does.
use std::io::{Read, Write};

const FORMATS: &str = r#"{"id":"stub1","title":"Stub video: part one","duration":12.5,"formats":[
{"format_id":"sb0","ext":"mhtml","vcodec":"none","acodec":"none","protocol":"mhtml"},
{"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2","abr":129.5,"filesize":300000,"protocol":"https"},
{"format_id":"18","ext":"mp4","vcodec":"avc1.42001E","acodec":"mp4a.40.2","height":360,"filesize":400000,"protocol":"https"},
{"format_id":"22","ext":"mp4","vcodec":"avc1.64001F","acodec":"mp4a.40.2","height":720,"filesize":1000000,"protocol":"https"},
{"format_id":"137","ext":"mp4","vcodec":"avc1.640028","acodec":"none","height":1080,"filesize":9000000,"protocol":"https"},
{"format_id":"hls-1","ext":"mp4","vcodec":"avc1","acodec":"mp4a","height":720,"protocol":"m3u8_native"}
]}"#;

fn byte(i: u64) -> u8 {
    (i.wrapping_mul(2654435761) >> 7) as u8
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        println!("2099.01.02");
        return;
    }
    let url = args.last().cloned().unwrap_or_default();
    if url.contains("fail") {
        eprintln!("ERROR: [generic] Unsupported URL: {url}");
        std::process::exit(1);
    }
    if args.iter().any(|a| a == "-J") {
        println!("{FORMATS}");
        return;
    }
    let pos = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone());
    let format = pos("-f").unwrap_or_default();
    let template = pos("-o").expect("-o");
    let (ext, total) = match format.as_str() {
        "140" => ("m4a", 300_000u64),
        "18" => ("mp4", 400_000),
        _ => ("mp4", 1_000_000),
    };
    let path = template.replace("%(ext)s", ext).replace("%%", "%");
    // the log sits next to the output, so tests running side by side do not mix
    let log = std::path::Path::new(&path).parent().unwrap().join("stub.log");
    let mut logf = std::fs::OpenOptions::new().create(true).append(true).open(&log).unwrap();
    writeln!(logf, "ARGS {}", args.join(" | ")).unwrap();
    let part = format!("{path}.part");
    let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if have > 0 {
        writeln!(logf, "RESUMED {have}").unwrap();
        // the part must be what we wrote
        let mut buf = vec![0u8; have as usize];
        std::fs::File::open(&part).unwrap().read_exact(&mut buf).unwrap();
        assert!(buf.iter().enumerate().all(|(i, b)| *b == byte(i as u64)), "the partial file is damaged");
    }
    println!("[download] Destination: {path}");
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&part).unwrap();
    let mut done = have;
    let step = 40_000u64;
    while done < total {
        let n = step.min(total - done);
        let chunk: Vec<u8> = (done..done + n).map(byte).collect();
        file.write_all(&chunk).unwrap();
        file.flush().unwrap();
        done += n;
        println!("DLP {done} {total} NA 1000000.0");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(file);
    std::fs::rename(&part, &path).unwrap();
}
