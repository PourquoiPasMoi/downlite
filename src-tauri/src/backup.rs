//! Export and import: settings and the download list in one JSON file.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use tauri::AppHandle;

use crate::engine::model::{DownloadRecord, Settings};
use crate::engine::util::now_ms;
use crate::engine::DownloadManager;
use crate::torrent::TorrentHub;

const APP: &str = "DownLite";
const FORMAT: u32 = 1;
/// A backup is small; refuse anything absurd rather than read it into memory.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Backup {
    app: String,
    #[serde(default)]
    format: u32,
    #[serde(default)]
    exported_at: u64,
    #[serde(default)]
    version: String,
    #[serde(default)]
    settings: serde_json::Value,
    /// Downloads as saved on disk (cookies and other headers removed).
    #[serde(default)]
    downloads: Vec<serde_json::Value>,
    /// Torrents by their magnet link or .torrent address.
    #[serde(default)]
    torrents: Vec<TorrentEntry>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct TorrentEntry {
    source: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub settings_applied: bool,
    pub downloads_added: usize,
    pub downloads_skipped: usize,
    pub torrents_added: usize,
    pub torrents_skipped: usize,
    /// Things that could not be imported, one line each.
    pub problems: Vec<String>,
}

/// The torrents worth exporting: the address they came from.
fn torrent_entries(hub: &TorrentHub) -> Vec<TorrentEntry> {
    hub.list()
        .into_iter()
        .filter(|t| !t.url.trim().is_empty())
        .map(|t| TorrentEntry { source: t.url.trim().to_string(), name: t.file_name })
        .collect()
}

/// The settings as written to a backup: nothing that is a login. The proxy
/// keeps its address and type, but not the user name (its password is never
/// part of the settings at all).
fn exportable_settings(mgr: &DownloadManager) -> Result<serde_json::Value, String> {
    let mut v = serde_json::to_value(mgr.settings()).map_err(|e| e.to_string())?;
    if let Some(p) = v.get_mut("proxy").and_then(|p| p.as_object_mut()) {
        p.insert("username".into(), "".into());
        p.insert("passwordSet".into(), false.into());
    }
    Ok(v)
}

pub fn export(path: &Path, mgr: &DownloadManager, hub: &TorrentHub) -> Result<String, String> {
    let backup = Backup {
        app: APP.into(),
        format: FORMAT,
        exported_at: now_ms(),
        version: crate::updater::VERSION.into(),
        settings: exportable_settings(mgr)?,
        downloads: mgr
            .export_records()
            .iter()
            .map(|r| serde_json::to_value(r).unwrap_or_default())
            .collect(),
        torrents: torrent_entries(hub),
    };
    let data = serde_json::to_vec_pretty(&backup).map_err(|e| e.to_string())?;
    std::fs::write(path, data).map_err(|e| format!("Could not write the file: {e}"))?;
    Ok(format!(
        "Exported settings, {} download{} and {} torrent{}",
        backup.downloads.len(),
        if backup.downloads.len() == 1 { "" } else { "s" },
        backup.torrents.len(),
        if backup.torrents.len() == 1 { "" } else { "s" },
    ))
}

/// The same address in a different spelling (case, a trailing slash) counts as
/// the same torrent; magnet links are compared by their info hash.
fn torrent_key(source: &str) -> String {
    let s = source.trim();
    if let Some(i) = s.to_ascii_lowercase().find("xt=urn:btih:") {
        let hash: String = s[i + 12..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        return format!("btih:{}", hash.to_ascii_lowercase());
    }
    s.trim_end_matches('/').to_ascii_lowercase()
}

pub async fn import(
    app: &AppHandle,
    path: &Path,
    mgr: &Arc<DownloadManager>,
    hub: &Arc<TorrentHub>,
) -> Result<ImportReport, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Could not open the file: {e}"))?;
    if meta.len() > MAX_BYTES {
        return Err("This file is too large to be a DownLite backup".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("Could not read the file: {e}"))?;
    let backup: Backup =
        serde_json::from_str(&text).map_err(|_| "This is not a DownLite backup file".to_string())?;
    if backup.app != APP {
        return Err("This is not a DownLite backup file".into());
    }
    if backup.format > FORMAT {
        return Err("This backup was made by a newer version of DownLite. Update the app first".into());
    }

    let mut report = ImportReport::default();

    // Settings: the file's values win, anything it leaves out stays as it is.
    if let Some(imported) = backup.settings.as_object() {
        let mut merged = serde_json::to_value(mgr.settings()).map_err(|e| e.to_string())?;
        if let Some(cur) = merged.as_object_mut() {
            for (k, v) in imported {
                // An empty download folder would be refused; keep the current one.
                if k == "downloadDir" && v.as_str().is_none_or(|s| s.trim().is_empty()) {
                    continue;
                }
                // A backup has no proxy user name: keep the one this PC has.
                if k == "proxy" {
                    if let (Some(new), Some(old)) = (v.as_object(), cur.get("proxy").and_then(|p| p.as_object())) {
                        let mut merged = new.clone();
                        if new.get("username").and_then(|u| u.as_str()).is_none_or(str::is_empty) {
                            for key in ["username", "passwordSet"] {
                                if let Some(o) = old.get(key) {
                                    merged.insert(key.into(), o.clone());
                                }
                            }
                        }
                        cur.insert(k.clone(), merged.into());
                        continue;
                    }
                }
                cur.insert(k.clone(), v.clone());
            }
        }
        match serde_json::from_value::<Settings>(merged) {
            Ok(s) => match crate::apply_settings(app, mgr, hub, s) {
                Ok(_) => report.settings_applied = true,
                Err(e) => report.problems.push(format!("Settings were not imported: {e}")),
            },
            Err(e) => report.problems.push(format!("Settings were not imported: {e}")),
        }
    }

    // Downloads, skipping the ones already in the list.
    let mut records: Vec<DownloadRecord> = Vec::new();
    for v in backup.downloads {
        match serde_json::from_value::<DownloadRecord>(v) {
            Ok(r) => records.push(r),
            Err(_) => report.downloads_skipped += 1,
        }
    }
    let (added, skipped) = mgr.import_records(records);
    report.downloads_added = added;
    report.downloads_skipped += skipped;

    // Torrents: added stopped, so nothing starts the torrent engine or the
    // network until the person resumes one.
    let mut known: std::collections::HashSet<String> =
        hub.list().iter().map(|t| torrent_key(&t.url)).collect();
    for t in backup.torrents {
        if t.source.trim().is_empty() || !known.insert(torrent_key(&t.source)) {
            report.torrents_skipped += 1;
            continue;
        }
        match hub.add_source(t.source.clone(), false).await {
            Ok(_) => report.torrents_added += 1,
            Err(e) => {
                report.torrents_skipped += 1;
                let label = if t.name.is_empty() { t.source } else { t.name };
                report.problems.push(format!("{label}: {e}"));
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::{exportable_settings, torrent_key};
    use crate::engine::model::DownloadView;
    use crate::engine::DownloadManager;

    #[test]
    fn an_export_has_no_proxy_login() {
        let dir = std::env::temp_dir().join(format!("downlite-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mgr = DownloadManager::new(Box::new(|_: Vec<DownloadView>| {}), dir.join("data"), dir.join("dl"));
        let mut s = mgr.settings();
        s.proxy.mode = "manual".into();
        s.proxy.host = "proxy.example.com".into();
        s.proxy.port = 3128;
        s.proxy.username = "bob".into();
        s.proxy.password = "export-secret-1".into();
        mgr.update_settings(s).unwrap();
        let v = exportable_settings(&mgr).unwrap();
        let text = v.to_string();
        assert!(!text.contains("export-secret-1") && !text.contains("bob"), "{text}");
        assert_eq!(v["proxy"]["host"], "proxy.example.com");
        assert_eq!(v["proxy"]["passwordSet"], false);
        // the app itself still has them
        assert_eq!(mgr.settings().proxy.username, "bob");
        assert!(mgr.settings().proxy.password_set);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn torrent_keys() {
        assert_eq!(
            torrent_key("magnet:?xt=urn:btih:ABCDEF0123&dn=x"),
            torrent_key("magnet:?dn=y&xt=urn:btih:abcdef0123")
        );
        assert_eq!(torrent_key("https://e.com/a.torrent/"), torrent_key("HTTPS://E.com/a.torrent"));
        assert_ne!(torrent_key("magnet:?xt=urn:btih:aaa"), torrent_key("magnet:?xt=urn:btih:bbb"));
    }
}
