//! Clipboard monitoring: when an address to a file (zip, exe, mp4…) is
//! copied anywhere, offer to download it.
//!
//! Windows bumps a sequence number on every clipboard change, so the text is
//! only read when something new was copied.

use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Manager};

use crate::bridge::ExternalDownload;
use crate::engine::model::Category;
use crate::engine::util::{classify, filename_from_url};
use crate::engine::DownloadManager;

const POLL: Duration = Duration::from_millis(700);

pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last_seq = sequence();
        // Whatever is on the clipboard at startup was not copied for us.
        let mut last_text = read_text().unwrap_or_default();
        loop {
            std::thread::sleep(POLL);
            let seq = sequence();
            if seq == last_seq {
                continue;
            }
            last_seq = seq;
            let Some(mgr) = app.try_state::<Arc<DownloadManager>>() else { continue };
            if !mgr.settings().monitor_clipboard {
                continue;
            }
            let Some(text) = read_text() else { continue };
            let text = text.trim().to_string();
            if text == last_text {
                continue;
            }
            last_text = text.clone();
            let cats = mgr.settings().categories;
            if let Some(links) = link_list(&text) {
                // several addresses copied together: the link grabber lists what is behind them
                if links.iter().any(|l| !mgr.has_url(l)) {
                    crate::on_clipboard_links(&app, links);
                }
            } else if let Some(url) = download_link(&text, &cats) {
                if !mgr.has_url(&url) {
                    crate::on_clipboard_link(
                        &app,
                        ExternalDownload {
                            url,
                            referrer: None,
                            cookies: None,
                            user_agent: None,
                            file_name: None,
                            kind: None,
                            title: None,
                        },
                    );
                }
            }
        }
    });
}

/// A single http(s) address whose path ends in a known file type, a link
/// to a .torrent file, or a magnet link.
fn download_link(text: &str, categories: &[Category]) -> Option<String> {
    if text.len() > 4096 || text.chars().any(char::is_whitespace) {
        return None;
    }
    if text.starts_with("magnet:?xt=") || (text.starts_with("http") && crate::torrent::is_torrent_source(text)) {
        return Some(text.to_string());
    }
    let url = reqwest::Url::parse(text).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let name = filename_from_url(&url)?;
    let lower = name.to_ascii_lowercase();
    // a stream playlist: the Add dialog then offers its qualities
    if lower.ends_with(".m3u8") || lower.ends_with(".mpd") {
        return Some(text.to_string());
    }
    classify(categories, &name).map(|_| text.to_string())
}

/// Two or more http(s) addresses and nothing else: a list of links copied
/// from a page, one per line.
fn link_list(text: &str) -> Option<Vec<String>> {
    if text.len() > 256 * 1024 {
        return None;
    }
    let mut links: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let url = reqwest::Url::parse(word).ok()?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return None;
        }
        if !links.iter().any(|l| l == word) {
            links.push(word.to_string());
        }
    }
    (links.len() >= 2).then_some(links)
}

/// The text on the clipboard, for the window (empty when there is none).
#[tauri::command]
pub fn clipboard_read() -> String {
    read_text().unwrap_or_default()
}

/// Put text on the clipboard, for the window's "Copy" buttons.
#[tauri::command]
pub fn clipboard_write(text: String) -> Result<(), String> {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).map_err(|e| e.to_string())
}

fn read_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

#[cfg(windows)]
fn sequence() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
fn sequence() -> u32 {
    // Fallback: compare the text itself every poll.
    0
}

#[cfg(test)]
mod tests {
    use super::download_link as link;
    use crate::engine::model::default_categories;

    fn download_link(text: &str) -> Option<String> {
        link(text, &default_categories())
    }

    #[test]
    fn detects_file_links_only() {
        assert!(download_link("https://cdimage.kali.org/x/kali.iso").is_some());
        assert!(download_link("https://example.com/setup.exe?token=1").is_some());
        assert!(download_link("https://example.com/page.html").is_none());
        assert!(download_link("https://cdn.example.com/v/master.m3u8?sig=1").is_some());
        assert!(download_link("https://cdn.example.com/v/manifest.mpd").is_some());
        assert!(download_link("https://example.com/").is_none());
        assert!(download_link("see https://example.com/a.zip").is_none());
        assert!(download_link("ftp://example.com/a.zip").is_none());
        assert!(download_link("magnet:?xt=urn:btih:abc&dn=x").is_some());
        assert!(download_link("https://example.com/linux.torrent").is_some());
    }

    #[test]
    fn a_copied_list_of_addresses() {
        use super::link_list;
        let two = link_list("https://host.example/a1#Game.part01.rar\r\nhttps://host.example/b2#Game.part02.rar\n").unwrap();
        assert_eq!(two, ["https://host.example/a1#Game.part01.rar", "https://host.example/b2#Game.part02.rar"]);
        assert_eq!(link_list("https://a.example/x https://a.example/x https://a.example/y").unwrap().len(), 2);
        assert!(link_list("https://host.example/only-one").is_none());
        assert!(link_list("see https://a.example/x and https://a.example/y").is_none());
        assert!(link_list("https://a.example/x magnet:?xt=urn:btih:abc").is_none());
        assert!(link_list("").is_none());
    }
}
