use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use super::util::part_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Connecting,
    Downloading,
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
}

impl DownloadRecord {
    pub fn final_path(&self) -> PathBuf {
        PathBuf::from(&self.save_dir).join(&self.file_name)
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
    /// Keep sharing finished torrents with other people (seeding).
    pub seed_torrents: bool,
    /// Torrent upload limit in KiB/s, 0 = unlimited.
    pub upload_limit_kbps: u64,
    /// Stop sharing a finished torrent once it has sent this many times its size, 0 = never.
    pub seed_ratio: f64,
    /// Open magnet links and .torrent files with DownLite.
    pub handle_magnets: bool,
    pub schedule: Schedule,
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
            seed_torrents: false,
            upload_limit_kbps: 0,
            seed_ratio: 0.0,
            handle_magnets: true,
            schedule: Schedule::default(),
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
}
