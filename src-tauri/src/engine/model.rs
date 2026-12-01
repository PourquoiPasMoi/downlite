use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use super::util::part_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Connecting,
    Downloading,
    /// The connection dropped; the download waits and tries again by itself.
    Waiting,
    Paused,
    Completed,
    Error,
}

impl Status {
    pub fn is_active(self) -> bool {
        matches!(self, Status::Connecting | Status::Downloading)
    }
}

/// A byte range `[start, end)` of the file, of which `downloaded` bytes
/// (counted from `start`) are already on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
    /// A worker currently owns this segment (runtime only).
    #[serde(skip)]
    pub claimed: bool,
}

impl Segment {
    pub fn new(start: u64, end: u64) -> Self {
        Self { start, end, downloaded: 0, claimed: false }
    }
    pub fn pos(&self) -> u64 {
        self.start + self.downloaded
    }
    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
    pub fn remaining(&self) -> u64 {
        self.end.saturating_sub(self.pos())
    }
}

/// Persistent description of one download.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: String,
    pub url: String,
    /// Cookie / Referer / User-Agent sent by the browser extension.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub file_name: String,
    pub save_dir: String,
    pub total_size: Option<u64>,
    pub resumable: bool,
    pub segments: Vec<Segment>,
    pub status: Status,
    pub error: Option<String>,
    pub category: String,
    pub created_at: u64,
    pub completed_at: Option<u64>,
    /// Checksum the person expects (lower-case hex of an MD5, SHA-1 or SHA-256),
    /// checked when the download finishes.
    #[serde(default)]
    pub expected_hash: Option<String>,
    /// Result of that check: Some(true) matches, Some(false) does not.
    #[serde(default)]
    pub hash_ok: Option<bool>,
    /// It was running (or waiting its turn) when the app closed.
    #[serde(default)]
    pub resume: bool,
    /// This download's own speed limit in KiB/s, 0 = none. The tighter of this
    /// and the global limit applies.
    #[serde(default)]
    pub speed_limit_kbps: u64,
    /// The server (`host:port`) that wants a login for this download. The
    /// login itself is never stored here, see `creds`.
    #[serde(default)]
    pub auth_host: Option<String>,
    /// Set for a stream (HLS, DASH) or a page handled by yt-dlp: the download
    /// is made of parts or run by another program instead of range requests.
    #[serde(default)]
    pub stream: Option<StreamTask>,
}

/// What makes a download a stream rather than one file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamTask {
    /// hls | dash | ytdlp
    pub kind: String,
    /// hls: the media playlist; dash: the representation id; ytdlp: the format id
    pub source: String,
    /// video | audio
    pub role: String,
    /// Parts the stream had when it was added; a different count later means
    /// the stream changed and the saved parts are no use.
    pub parts: u32,
    /// Hex bit map of the parts that are on disk (bit i = part i, lowest bit first).
    pub done: String,
    pub duration: f64,
    /// Bits per second the stream announced, to estimate its size at the start.
    pub bandwidth: u64,
    /// A sentence for the details panel ("The sound is saved as a second file...").
    pub note: Option<String>,
}

impl StreamTask {
    pub fn is_done(&self, i: usize) -> bool {
        self.done.as_bytes().get(i / 4).and_then(|c| (*c as char).to_digit(16)).is_some_and(|d| d & (1 << (i % 4)) != 0)
    }
    pub fn set_done(&mut self, i: usize, on: bool) {
        let mut v: Vec<u8> = self.done.bytes().collect();
        if v.len() <= i / 4 {
            if !on {
                return;
            }
            v.resize(i / 4 + 1, b'0');
        }
        let d = (v[i / 4] as char).to_digit(16).unwrap_or(0);
        let d = if on { d | (1 << (i % 4)) } else { d & !(1 << (i % 4)) };
        v[i / 4] = std::char::from_digit(d, 16).unwrap_or('0') as u8;
        self.done = String::from_utf8(v).unwrap_or_default();
    }
}

impl DownloadRecord {
    pub fn final_path(&self) -> PathBuf {
        PathBuf::from(&self.save_dir).join(&self.file_name)
    }
    /// Where the parts of a stream wait until they are joined.
    pub fn parts_dir(&self) -> PathBuf {
        let mut s = self.final_path().into_os_string();
        s.push(".parts");
        PathBuf::from(s)
    }
    pub fn part_path(&self) -> PathBuf {
        part_path(&self.final_path())
    }
    pub fn downloaded(&self) -> u64 {
        self.segments.iter().map(|s| s.downloaded.min(s.len())).sum()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentView {
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
}

/// What the UI receives.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadView {
    pub id: String,
    pub url: String,
    pub file_name: String,
    pub save_dir: String,
    pub total_size: Option<u64>,
    pub downloaded: u64,
    pub resumable: bool,
    pub status: Status,
    /// Stop was requested; connections are closing.
    pub stopping: bool,
    pub error: Option<String>,
    pub category: String,
    pub created_at: u64,
    pub completed_at: Option<u64>,
    /// Bytes per second (smoothed).
    pub speed: u64,
    /// Seconds left, when computable.
    pub eta: Option<u64>,
    pub connections: usize,
    pub segments: Vec<SegmentView>,
    pub expected_hash: Option<String>,
    pub hash_ok: Option<bool>,
    /// The expected checksum is being computed right now.
    pub hash_checking: bool,
    pub speed_limit_kbps: u64,
    /// hls | dash | ytdlp for a stream, else None.
    pub stream: Option<String>,
    /// video | audio, for a stream.
    pub role: Option<String>,
    /// A plain sentence about this download for the details panel.
    pub note: Option<String>,
}

/// Name of the category for files that match no other one.
pub const GENERAL: &str = "General";
/// Name of the category every torrent belongs to.
pub const TORRENTS: &str = "Torrents";
/// Icons a category can use (the UI draws them from its own sprite).
pub const CATEGORY_ICONS: [&str; 8] = ["tag", "package", "doc", "music", "app", "film", "file", "folder"];
/// Colour themes and accents the UI knows.
pub const THEMES: [&str; 3] = ["system", "dark", "light"];
pub const ACCENTS: [&str; 6] = ["amber", "blue", "green", "violet", "rose", "teal"];

/// A group of file types and where it is saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Category {
    pub name: String,
    /// Lower case, no dot.
    pub extensions: Vec<String>,
    /// A sub-folder of the download folder, a full path, or empty for the
    /// download folder itself.
    pub folder: String,
    pub icon: String,
}

impl Default for Category {
    fn default() -> Self {
        Self { name: String::new(), extensions: Vec::new(), folder: String::new(), icon: "tag".into() }
    }
}

/// The categories a fresh install starts with (General and Torrents are
/// built in and not part of this list).
pub fn default_categories() -> Vec<Category> {
    let make = |name: &str, icon: &str, exts: &[&str]| Category {
        name: name.into(),
        extensions: exts.iter().map(|e| e.to_string()).collect(),
        folder: name.into(),
        icon: icon.into(),
    };
    vec![
        make("Compressed", "package", &[
            "zip", "rar", "7z", "gz", "tgz", "tar", "bz2", "xz", "zst", "arj", "cab", "lzh", "z", "iso", "img",
        ]),
        make("Documents", "doc", &[
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "rtf", "odt", "ods", "odp", "epub", "csv", "md",
        ]),
        make("Music", "music", &[
            "mp3", "wav", "flac", "aac", "ogg", "m4a", "wma", "opus", "aif", "aiff", "mid", "midi",
        ]),
        make("Programs", "app", &[
            "exe", "msi", "msix", "appx", "apk", "dmg", "pkg", "deb", "rpm", "bat", "appimage",
        ]),
        make("Video", "film", &[
            "mp4", "mkv", "avi", "mov", "wmv", "webm", "flv", "m4v", "mpg", "mpeg", "3gp", "ts", "ogv",
        ]),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub download_dir: String,
    /// Connections per download (default: 8).
    pub connections: u8,
    /// Downloads running at the same time.
    pub max_active: u8,
    /// Global limit in KiB/s, 0 = unlimited.
    pub speed_limit_kbps: u64,
    /// Save into Downloads\<Category> folders.
    pub categorize: bool,
    /// Closing the window keeps the app running in the tray.
    pub minimize_to_tray: bool,
    /// Windows notification when a download finishes or fails.
    pub notify: bool,
    /// Show the "Add download" dialog for browser downloads (else start at once).
    pub confirm_browser_downloads: bool,
    /// Offer to download links to files that are copied to the clipboard.
    pub monitor_clipboard: bool,
    /// Launch hidden in the tray when Windows starts.
    pub start_with_windows: bool,
    /// Downloads that were running when the app closed start again with it.
    pub resume_on_start: bool,
    /// After the connection drops, wait for it to come back and carry on.
    pub auto_reconnect: bool,
    /// Keep sharing finished torrents with other people (seeding).
    pub seed_torrents: bool,
    /// Torrent upload limit in KiB/s, 0 = unlimited.
    pub upload_limit_kbps: u64,
    /// Stop sharing a finished torrent once it has sent this many times its size, 0 = never.
    pub seed_ratio: f64,
    /// Open magnet links and .torrent files with DownLite.
    pub handle_magnets: bool,
    /// File types and their folders; a file that matches none is General.
    pub categories: Vec<Category>,
    /// Folder of General files (empty: the download folder itself).
    pub general_folder: String,
    /// Folder of torrents.
    pub torrent_folder: String,
    /// system | dark | light
    pub theme: String,
    /// One of `ACCENTS`.
    pub accent: String,
    pub schedule: Schedule,
    /// Speed limits that change with the time of day.
    pub bandwidth: Bandwidth,
    pub proxy: ProxySettings,
    pub ytdlp: YtdlpSettings,
}

/// The optional yt-dlp helper for pages DownLite cannot read itself.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct YtdlpSettings {
    pub enabled: bool,
    /// Full path of yt-dlp.exe; empty means the copy DownLite keeps in its own data folder.
    pub path: String,
}

pub const PROXY_MODES: [&str; 3] = ["none", "system", "manual"];
pub const PROXY_KINDS: [&str; 3] = ["http", "https", "socks5"];

/// The proxy downloads, address checks and update checks go through.
/// Torrents do not use it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxySettings {
    /// none | system | manual
    pub mode: String,
    /// http | https | socks5 (manual only)
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Only travels from the settings screen to the engine: it is never
    /// written to the settings file, an export, or sent back to the screen.
    #[serde(skip_serializing)]
    pub password: String,
    /// A proxy password is stored (encrypted, outside the settings file).
    pub password_set: bool,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            mode: "system".into(),
            kind: "http".into(),
            host: String::new(),
            port: 8080,
            username: String::new(),
            password: String::new(),
            password_set: false,
        }
    }
}

/// A user name and password typed in the login prompt.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginInput {
    pub user: String,
    pub password: String,
    /// Keep it (encrypted) for this server, instead of only until the app closes.
    #[serde(default)]
    pub remember: bool,
}

/// Time ranges with their own global speed limit.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Bandwidth {
    pub enabled: bool,
    /// The first range that matches the time of day decides; outside every
    /// range the plain speed limit applies.
    pub rules: Vec<BandwidthRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BandwidthRule {
    /// Monday..Sunday: the days the range starts on.
    pub days: [bool; 7],
    /// "HH:MM" local time; a range that ends before it starts runs past midnight.
    pub start: String,
    pub end: String,
    /// KiB/s, 0 = unlimited.
    pub limit_kbps: u64,
}

impl Default for BandwidthRule {
    fn default() -> Self {
        Self { days: [true; 7], start: "00:00".into(), end: "07:00".into(), limit_kbps: 0 }
    }
}

/// "07:30" -> minutes since midnight.
pub fn minutes_of(hm: &str) -> Option<u32> {
    let (h, m) = hm.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl Bandwidth {
    /// The limit (KiB/s, 0 = unlimited) of the range that covers this moment,
    /// or None when no range does. `weekday` counts from Monday = 0.
    pub fn limit_at(&self, weekday: usize, minute: u32) -> Option<u64> {
        if !self.enabled {
            return None;
        }
        let yesterday = (weekday + 6) % 7;
        self.rules.iter().find_map(|r| {
            let (Some(a), Some(b)) = (minutes_of(&r.start), minutes_of(&r.end)) else { return None };
            let hit = if a == b {
                r.days[weekday] // the whole day
            } else if a < b {
                r.days[weekday] && minute >= a && minute < b
            } else {
                // past midnight: the evening belongs to the day it started on,
                // the early morning to the day before
                (r.days[weekday] && minute >= a) || (r.days[yesterday] && minute < b)
            };
            hit.then_some(r.limit_kbps)
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Schedule {
    pub enabled: bool,
    /// "HH:MM" local time.
    pub start_time: String,
    pub stop_enabled: bool,
    pub stop_time: String,
    /// Monday..Sunday.
    pub days: [bool; 7],
    /// What to do when a scheduled run has nothing left: none | exit | sleep | shutdown.
    pub on_complete: String,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            enabled: false,
            start_time: "02:00".into(),
            stop_enabled: false,
            stop_time: "07:00".into(),
            days: [true; 7],
            on_complete: "none".into(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: String::new(),
            connections: 8,
            max_active: 3,
            speed_limit_kbps: 0,
            categorize: true,
            minimize_to_tray: true,
            notify: true,
            confirm_browser_downloads: true,
            monitor_clipboard: true,
            start_with_windows: false,
            resume_on_start: false,
            auto_reconnect: true,
            seed_torrents: false,
            upload_limit_kbps: 0,
            seed_ratio: 0.0,
            handle_magnets: true,
            categories: default_categories(),
            general_folder: String::new(),
            torrent_folder: TORRENTS.into(),
            theme: "system".into(),
            accent: "amber".into(),
            schedule: Schedule::default(),
            bandwidth: Bandwidth::default(),
            proxy: ProxySettings::default(),
            ytdlp: YtdlpSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeInfo {
    pub url: String,
    pub final_url: String,
    pub file_name: String,
    pub total_size: Option<u64>,
    pub resumable: bool,
    pub content_type: Option<String>,
    pub category: String,
    pub suggested_dir: String,
    /// hls | dash when the address is a stream manifest, which the Add dialog
    /// then lists the qualities of.
    pub stream: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::util::{category_for, check_folder, classify, folder_path};
    use std::path::Path;

    #[test]
    fn old_settings_file_still_loads() {
        // A 1.3.0 file: none of the category or appearance fields.
        let old = r#"{"downloadDir":"D:\\Dl","connections":4,"categorize":true,"schedule":{"enabled":true}}"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(s.connections, 4);
        assert_eq!(s.categories, default_categories());
        assert_eq!(s.torrent_folder, "Torrents");
        assert_eq!(s.general_folder, "");
        assert_eq!((s.theme.as_str(), s.accent.as_str()), ("system", "amber"));
        assert!(s.schedule.enabled && s.schedule.stop_time == "07:00");
        assert!(!s.resume_on_start && s.auto_reconnect);
        assert!(!s.bandwidth.enabled && s.bandwidth.rules.is_empty());
        assert_eq!((s.proxy.mode.as_str(), s.proxy.kind.as_str(), s.proxy.port), ("system", "http", 8080));
    }

    #[test]
    fn the_proxy_password_is_never_written() {
        let mut s = Settings::default();
        s.proxy.password = "hunter2-secret".into();
        s.proxy.username = "bob".into();
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("hunter2-secret") && !json.contains("\"password\""));
        // ...but it can still be read from what the settings screen sends
        let back: Settings = serde_json::from_str(r#"{"proxy":{"mode":"manual","password":"pw"}}"#).unwrap();
        assert_eq!((back.proxy.mode.as_str(), back.proxy.password.as_str()), ("manual", "pw"));
    }

    fn rule(days: [bool; 7], start: &str, end: &str, limit: u64) -> BandwidthRule {
        BandwidthRule { days, start: start.into(), end: end.into(), limit_kbps: limit }
    }

    #[test]
    fn an_old_download_list_still_loads() {
        // A 1.3.0 downloads.json entry: none of the checksum, limit, login or resume fields.
        let old = r#"[{"id":"x","url":"http://a/b","headers":[],"file_name":"b","save_dir":"D:/d","total_size":10,"resumable":true,"segments":[{"start":0,"end":10,"downloaded":4}],"status":"downloading","error":null,"category":"General","created_at":1,"completed_at":null}]"#;
        let recs: Vec<DownloadRecord> = serde_json::from_str(old).unwrap();
        let r = &recs[0];
        assert_eq!((r.expected_hash.clone(), r.hash_ok, r.resume, r.speed_limit_kbps, r.auth_host.clone()), (None, None, false, 0, None));
        assert_eq!(r.downloaded(), 4);
    }

    #[test]
    fn bandwidth_ranges() {
        let all = [true; 7];
        let mut b = Bandwidth {
            enabled: true,
            // unlimited from midnight to 07:00, 500 KB/s the rest of the day
            rules: vec![rule(all, "00:00", "07:00", 0), rule(all, "07:00", "00:00", 500)],
        };
        assert_eq!(b.limit_at(2, 0), Some(0));
        assert_eq!(b.limit_at(2, 6 * 60 + 59), Some(0));
        assert_eq!(b.limit_at(2, 7 * 60), Some(500));
        assert_eq!(b.limit_at(2, 23 * 60 + 59), Some(500));
        // switched off: nothing applies
        b.enabled = false;
        assert_eq!(b.limit_at(2, 0), None);
        b.enabled = true;

        // weekdays only (Mon..Fri), 09:00-17:00; a gap means "no range"
        let weekdays = [true, true, true, true, true, false, false];
        let b = Bandwidth { enabled: true, rules: vec![rule(weekdays, "09:00", "17:00", 100)] };
        assert_eq!(b.limit_at(0, 9 * 60), Some(100));
        assert_eq!(b.limit_at(0, 17 * 60), None);
        assert_eq!(b.limit_at(5, 10 * 60), None); // Saturday

        // past midnight: 22:00-06:00 starting on Friday covers Saturday morning, not Monday morning
        let fri = [false, false, false, false, true, false, false];
        let b = Bandwidth { enabled: true, rules: vec![rule(fri, "22:00", "06:00", 50)] };
        assert_eq!(b.limit_at(4, 23 * 60), Some(50));
        assert_eq!(b.limit_at(5, 5 * 60), Some(50));
        assert_eq!(b.limit_at(5, 23 * 60), None);
        assert_eq!(b.limit_at(0, 5 * 60), None);

        // same start and end: the whole day; the first match wins; bad times never match
        let b = Bandwidth {
            enabled: true,
            rules: vec![rule(all, "xx", "07:00", 1), rule(all, "00:00", "00:00", 7), rule(all, "00:00", "12:00", 9)],
        };
        assert_eq!(b.limit_at(3, 600), Some(7));
    }

    #[test]
    fn default_categories_match_the_old_fixed_ones() {
        for (file, cat) in [
            ("a.zip", "Compressed"), ("b.ISO", "Compressed"), ("c.pdf", "Documents"), ("d.md", "Documents"),
            ("e.flac", "Music"), ("f.exe", "Programs"), ("g.appimage", "Programs"), ("h.mkv", "Video"),
            ("i.ts", "Video"), ("j.unknown", "General"), ("noext", "General"),
        ] {
            assert_eq!(category_for(file), cat, "{file}");
        }
        // Default folders are the category names, as before.
        for c in default_categories() {
            assert_eq!(c.folder, c.name);
        }
    }

    #[test]
    fn custom_categories_classify_and_place() {
        let cats = vec![
            Category { name: "Fonts".into(), extensions: vec!["ttf".into(), "otf".into()], folder: "Fonts".into(), icon: "tag".into() },
            Category { name: "Zips".into(), extensions: vec!["zip".into()], folder: r"D:\Zips".into(), icon: "package".into() },
        ];
        assert_eq!(classify(&cats, "x.TTF").unwrap().name, "Fonts");
        assert_eq!(classify(&cats, "x.zip").unwrap().name, "Zips");
        assert!(classify(&cats, "x.mp4").is_none()); // no Video category any more: General
        let base = Path::new(r"C:\Downloads");
        assert_eq!(folder_path(base, "Fonts"), Path::new(r"C:\Downloads\Fonts"));
        assert_eq!(folder_path(base, r"D:\Zips"), Path::new(r"D:\Zips"));
        assert_eq!(folder_path(base, ""), base);
        assert!(check_folder(r"D:\Zips").is_ok() && check_folder(r"Fonts\Web").is_ok());
        assert!(check_folder(r"..\x").is_err() && check_folder("a|b").is_err() && check_folder("C:x").is_err());
    }
}
