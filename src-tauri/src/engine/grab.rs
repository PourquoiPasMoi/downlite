//! Link grabbing: from the address of a web page to the file behind its
//! download button, or to the links on a page that is a list of them.
//!
//! A file host shows a page with one big "Download" button; the address of
//! the file is in the page, in the button's link or in the script the button
//! runs. `grab` reads the page, collects the addresses that could be that
//! file, and asks the server about each until one answers with a file.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Url;
use serde::{Deserialize, Serialize};

use super::manager::{DownloadManager, Job, LOGIN_MARK};
use super::model::GENERAL;
use super::probe::{describe, probe_typed, with_headers, Probe, ProbeError};
use super::util::{category_for, filename_from_url, sanitize_filename};
use super::worker::RunError;

/// A page is read up to here; a download button is never further down.
const MAX_PAGE: usize = 3 * 1024 * 1024;
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Addresses of one page that are asked about, best guess first.
const MAX_TRIES: usize = 5;
/// Links of one page that are followed.
const MAX_LINKS: usize = 300;

/// What was found behind one address.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grabbed {
    pub source: String,
    /// The file: the address itself, or the one behind the page's download button.
    pub file: Option<GrabFile>,
    /// No file, but the page links to these, which may lead to files.
    pub links: Vec<String>,
    /// The title of the page.
    pub title: String,
}

/// A file that can be added as it is: nothing more to ask the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrabFile {
    pub url: String,
    /// The page it was found on. Its address is read again from there when it expires.
    #[serde(default)]
    pub page: Option<String>,
    pub file_name: String,
    #[serde(default)]
    pub total_size: Option<u64>,
    #[serde(default)]
    pub resumable: bool,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub suggested_dir: String,
}

fn is_page(content_type: Option<&str>) -> bool {
    let t = content_type.unwrap_or("").trim().to_ascii_lowercase();
    t.starts_with("text/html") || t.starts_with("application/xhtml")
}

/// An answer to an address taken from a page: is it a file, rather than
/// another page or one of the page's own scripts and styles?
fn is_file(p: &Probe) -> bool {
    let t = p.content_type.as_deref().unwrap_or("").trim().to_ascii_lowercase();
    !(is_page(Some(&t))
        || t.starts_with("text/css")
        || t.starts_with("text/javascript")
        || t.starts_with("application/javascript")
        || t.starts_with("application/x-javascript")
        || t.starts_with("application/json")
        || t.starts_with("text/xml")
        || t.starts_with("application/xml"))
}

/// The browser's headers, with the page as the place the request comes from.
pub(crate) fn with_referer(headers: &[(String, String)], page: &str) -> Vec<(String, String)> {
    let mut h = headers.to_vec();
    if !h.iter().any(|(k, _)| k.eq_ignore_ascii_case("referer")) {
        h.push(("Referer".into(), page.to_string()));
    }
    h
}

async fn fetch_page(mgr: &DownloadManager, url: &str, headers: &[(String, String)]) -> Result<(String, Url), String> {
    let parsed = Url::parse(url.trim()).map_err(|e| format!("Invalid URL: {e}"))?;
    let client = mgr.client();
    let sent = super::net::send_get(&client, &parsed, |req| with_headers(req, headers));
    let resp = tokio::time::timeout(PAGE_TIMEOUT, sent)
        .await
        .map_err(|_| "The server did not answer".to_string())?
        .map_err(|e| format!("Could not connect: {}", describe(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("Server responded with {}", resp.status()));
    }
    let base = resp.url().clone();
    let mut body: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Ok(Some(chunk)) = tokio::time::timeout(PAGE_TIMEOUT, stream.next()).await {
        let Ok(chunk) = chunk else { break };
        body.extend_from_slice(&chunk);
        if body.len() >= MAX_PAGE {
            break;
        }
    }
    Ok((String::from_utf8_lossy(&body).to_string(), base))
}

// ---------------------------------------------------------------- reading a page

/// Where `needle` (lower case) starts in `hay` at or after `from`, whatever the case.
fn find_ci(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| hay[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#x2F;", "/")
        .replace("&#47;", "/")
        .replace("&nbsp;", " ")
}

/// An address as a script writes it: `https:\/\/host\/a?x=1\u0026y=2`.
fn unescape_js(s: &str) -> String {
    s.replace("\\/", "/").replace("\\u0026", "&").replace("\\x26", "&").replace("\\u003d", "=").replace("\\u003D", "=")
}

struct Tag {
    name: String,
    attrs: Vec<(String, String)>,
    /// Where the text after the tag starts.
    end: usize,
}

impl Tag {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    fn has(&self, name: &str) -> bool {
        self.attrs.iter().any(|(k, _)| k == name)
    }
}

/// The opening tags of a page, in order. What is inside scripts, styles and
/// comments is not markup and is skipped.
fn tags(html: &str) -> Vec<Tag> {
    let b = html.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = b[i..].iter().position(|c| *c == b'<') {
        i += off + 1;
        if b[i..].starts_with(b"!--") {
            i = find_ci(b, b"-->", i).map(|e| e + 3).unwrap_or(b.len());
            continue;
        }
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'-') {
            i += 1;
        }
        if i == start {
            continue; // a closing tag, or a "<" in the text
        }
        let name = html[start..i].to_ascii_lowercase();
        let mut attrs = Vec::new();
        loop {
            while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
                i += 1;
            }
            if i >= b.len() || b[i] == b'>' {
                break;
            }
            let k = i;
            while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
                i += 1;
            }
            if i == k {
                i += 1; // a stray character
                continue;
            }
            let key = html[k..i].to_ascii_lowercase();
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            let mut value = String::new();
            if i < b.len() && b[i] == b'=' {
                i += 1;
                while i < b.len() && b[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                    let q = b[i];
                    let v = i + 1;
                    i = b[v..].iter().position(|c| *c == q).map(|p| v + p).unwrap_or(b.len());
                    value = decode_entities(&html[v..i]);
                    i = (i + 1).min(b.len());
                } else {
                    let v = i;
                    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                        i += 1;
                    }
                    value = decode_entities(&html[v..i]);
                }
            }
            attrs.push((key, value));
        }
        i = (i + 1).min(b.len());
        let end = i;
        if name == "script" || name == "style" {
            let close = if name == "script" { &b"</script"[..] } else { &b"</style"[..] };
            i = find_ci(b, close, i).unwrap_or(b.len());
        }
        out.push(Tag { name, attrs, end });
    }
    out
}

/// The words between a tag and its closing tag, without the markup in between.
fn inner_text(html: &str, from: usize, closing: &str) -> String {
    let b = html.as_bytes();
    let end = find_ci(b, closing.as_bytes(), from).unwrap_or(b.len()).min(from + 4000);
    let mut text = String::new();
    let mut in_tag = false;
    for c in html[from..floor_boundary(html, end)].chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                text.push(' ');
            }
            c if !in_tag => text.push(c),
            _ => {}
        }
    }
    decode_entities(&text).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// An address written on a page, read from where the page is.
fn join(base: &Url, raw: &str) -> Option<Url> {
    let raw = raw.trim();
    let lower = raw.to_ascii_lowercase();
    if raw.is_empty()
        || raw.starts_with('#')
        || lower.starts_with("javascript:")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("data:")
        || lower.starts_with("blob:")
        || lower.starts_with("about:")
    {
        return None;
    }
    let u = base.join(raw).ok()?;
    matches!(u.scheme(), "http" | "https").then_some(u)
}

fn same_page(a: &Url, b: &Url) -> bool {
    let (mut a, mut b) = (a.clone(), b.clone());
    a.set_fragment(None);
    b.set_fragment(None);
    a == b
}

/// Does the path of an address say "this is the download"?
fn download_path(u: &Url) -> bool {
    let p = u.path().to_ascii_lowercase();
    p.contains("/dl") || p.contains("download") || p.contains("/get") || p.contains("/file") || p.contains("/d/")
}

/// The addresses a script would open: `window.open("...")`, `location.href = "..."`.
fn script_addresses(html: &str, base: &Url) -> Vec<(Url, i32)> {
    let b = html.as_bytes();
    let mut out = Vec::new();
    for (key, bonus) in [(&b"window.open("[..], 1), (&b"location"[..], 0)] {
        let mut at = 0;
        while let Some(found) = find_ci(b, key, at) {
            at = found + key.len();
            let mut i = at;
            if key == b"location" {
                for tail in [&b".href"[..], &b".assign"[..], &b".replace"[..]] {
                    if b[i..].len() >= tail.len() && b[i..i + tail.len()].eq_ignore_ascii_case(tail) {
                        i += tail.len();
                        break;
                    }
                }
                while i < b.len() && b[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= b.len() || !matches!(b[i], b'=' | b'(') {
                    continue;
                }
                i += 1;
            }
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= b.len() || !matches!(b[i], b'"' | b'\'' | b'`') {
                continue;
            }
            let q = b[i];
            let start = i + 1;
            let Some(len) = b[start..].iter().take(2048).position(|c| *c == q || *c == b'\n') else { continue };
            if b[start + len] != q {
                continue;
            }
            let raw = decode_entities(&unescape_js(&html[start..start + len]));
            if raw.contains("${") || raw.contains(' ') {
                continue; // put together by the script: not an address yet
            }
            if let Some(u) = join(base, &raw) {
                let score = 5 + bonus + if download_path(&u) { 3 } else { 0 };
                out.push((u, score));
            }
        }
    }
    out
}

/// The addresses on a page that could be the file its download button gives,
/// best guess first.
fn candidates(html: &str, base: &Url) -> Vec<Url> {
    let mut found: Vec<(Url, i32)> = script_addresses(html, base);
    for t in tags(html) {
        let marked = |t: &Tag| {
            let id = format!("{} {}", t.attr("id").unwrap_or(""), t.attr("class").unwrap_or("")).to_ascii_lowercase();
            id.contains("download") || id.contains("btn-dl") || id.contains("dl-btn")
        };
        match t.name.as_str() {
            "a" => {
                let Some(u) = t.attr("href").and_then(|h| join(base, h)) else { continue };
                let mut score = 0;
                if t.has("download") {
                    score += 4;
                }
                if inner_text(html, t.end, "</a").to_ascii_lowercase().contains("download") {
                    score += 3;
                }
                if marked(&t) {
                    score += 2;
                }
                if download_path(&u) {
                    score += 2;
                }
                if score >= 3 {
                    found.push((u, score));
                }
            }
            "meta" if t.attr("http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("refresh")) => {
                let content = t.attr("content").unwrap_or("");
                if let Some(i) = find_ci(content.as_bytes(), b"url=", 0) {
                    if let Some(u) = join(base, content[i + 4..].trim_matches(['\'', '"', ' '])) {
                        found.push((u, 2));
                    }
                }
            }
            _ => {
                // a button that keeps its address in a data attribute
                for (k, v) in &t.attrs {
                    let named = matches!(k.as_str(), "data-url" | "data-href" | "data-link" | "data-file" | "data-src");
                    if (k.starts_with("data-") && k.contains("download")) || (named && marked(&t)) {
                        if let Some(u) = join(base, v) {
                            found.push((u, 3));
                        }
                    }
                }
            }
        }
    }
    found.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
    let mut seen = HashSet::new();
    found
        .into_iter()
        .map(|(u, _)| u)
        .filter(|u| !same_page(u, base) && seen.insert(u.to_string()))
        .take(MAX_TRIES)
        .collect()
}

fn page_title(html: &str) -> String {
    tags(html)
        .iter()
        .find(|t| t.name == "title")
        .map(|t| inner_text(html, t.end, "</title"))
        .unwrap_or_default()
}

/// Sites a page links to that never hold the file.
const NOT_FILE_HOSTS: [&str; 22] = [
    "facebook.com", "twitter.com", "x.com", "instagram.com", "youtube.com", "youtu.be", "t.me", "telegram.org",
    "discord.gg", "discord.com", "reddit.com", "linkedin.com", "pinterest.com", "tiktok.com", "whatsapp.com",
    "google.com", "wikipedia.org", "paypal.com", "patreon.com", "ko-fi.com", "twitch.tv", "steampowered.com",
];

fn host_of(u: &Url) -> String {
    let h = u.host_str().unwrap_or("").to_ascii_lowercase();
    h.strip_prefix("www.").map(str::to_string).unwrap_or(h)
}

/// The address names a file of a known type (an archive, a program, a video...).
fn names_a_file(u: &Url) -> bool {
    let Some(name) = filename_from_url(u) else { return false };
    let lower = name.to_ascii_lowercase();
    let page_like = [".html", ".htm", ".php", ".asp", ".aspx", ".jsp", ".txt", ".md", ".csv"];
    !page_like.iter().any(|e| lower.ends_with(e)) && category_for(&name) != GENERAL
}

/// The links of a page that are worth opening to look for a file: links to
/// files, and links to another site that the page has several of (a list of
/// parts on a file host). The site's own menus and its social links are not.
fn page_links(html: &str, base: &Url) -> Vec<String> {
    let mut all: Vec<Url> = Vec::new();
    for t in tags(html) {
        match t.name.as_str() {
            "a" => all.extend(t.attr("href").and_then(|h| join(base, h))),
            // a pasted list of addresses
            "pre" | "textarea" => {
                let closing = if t.name == "pre" { "</pre" } else { "</textarea" };
                let end = find_ci(html.as_bytes(), closing.as_bytes(), t.end).unwrap_or(html.len());
                let text = decode_entities(&html[t.end..end]);
                for word in text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'')) {
                    if word.starts_with("http://") || word.starts_with("https://") {
                        all.extend(join(base, word));
                    }
                }
            }
            _ => {}
        }
    }
    let here = host_of(base);
    let mut seen = HashSet::new();
    let all: Vec<Url> = all
        .into_iter()
        .filter(|u| !same_page(u, base) && seen.insert(u.to_string()))
        .filter(|u| {
            let h = host_of(u);
            !NOT_FILE_HOSTS.iter().any(|s| h == *s || h.ends_with(&format!(".{s}")))
        })
        .collect();
    let mut per_host: HashMap<String, usize> = HashMap::new();
    for u in all.iter().filter(|u| host_of(u) != here) {
        *per_host.entry(host_of(u)).or_default() += 1;
    }
    let few = per_host.values().sum::<usize>() <= 15;
    all.into_iter()
        .filter(|u| {
            let h = host_of(u);
            names_a_file(u) || (h != here && u.path().len() > 1 && (few || per_host.get(&h).copied().unwrap_or(0) >= 2))
        })
        .take(MAX_LINKS)
        .map(|u| u.to_string())
        .collect()
}

/// `https://host/abc#Name.part01.rar`: file hosts often put the name there.
fn name_in_fragment(url: &str) -> Option<String> {
    let frag = Url::parse(url.trim()).ok()?.fragment()?.to_string();
    let name = percent_encoding::percent_decode_str(&frag).decode_utf8_lossy().to_string();
    let ext = name.rsplit_once('.').map(|(_, e)| e)?;
    (!name.contains('/') && (2..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| sanitize_filename(&name))
}

// ---------------------------------------------------------------- the engine's side

impl DownloadManager {
    fn grab_file(&self, p: Probe, url: String, page: Option<String>, source: &str) -> GrabFile {
        // the server's name wins, unless it gave none worth keeping
        let mut name = p.file_name;
        if page.is_some() && category_for(&name) == GENERAL {
            if let Some(n) = name_in_fragment(source) {
                name = n;
            }
        }
        // such a server's download goes straight to where the address leads,
        // so that nothing redirects it on the way (see `net::get`)
        let url = match Url::parse(&url) {
            Ok(u) if super::net::browser_shaped(&u) => p.final_url.clone(),
            _ => url,
        };
        let (category, dir) = self.resolve(&name);
        GrabFile {
            url,
            page,
            file_name: name,
            total_size: p.total_size,
            resumable: p.resumable,
            category,
            suggested_dir: dir.to_string_lossy().to_string(),
        }
    }

    /// Look behind an address: the file it is, the file its page gives with
    /// its download button, or (with `follow`) the links of the page that
    /// may lead to files.
    pub async fn grab(&self, url: &str, headers: &[(String, String)], follow: bool) -> Result<Grabbed, String> {
        let source = url.trim().to_string();
        let (p, _) = self.probe_login(&source, headers, None).await.map_err(|e| e.split(LOGIN_MARK).next().unwrap_or("").to_string())?;
        if !is_page(p.content_type.as_deref()) {
            let file = self.grab_file(p, source.clone(), None, &source);
            return Ok(Grabbed { source, file: Some(file), links: Vec::new(), title: String::new() });
        }
        let (html, base) = fetch_page(self, &source, headers).await?;
        let title = page_title(&html);
        let from_page = with_referer(headers, base.as_str());
        let client = self.client();
        for c in candidates(&html, &base) {
            match probe_typed(&client, c.as_str(), &from_page, None).await {
                Ok(p) if is_file(&p) => {
                    let file = self.grab_file(p, c.to_string(), Some(source.clone()), &source);
                    return Ok(Grabbed { source, file: Some(file), links: Vec::new(), title });
                }
                _ => {}
            }
        }
        let links = if follow { page_links(&html, &base) } else { Vec::new() };
        Ok(Grabbed { source, file: None, links, title })
    }
}

/// A download that came from a page is about to run: when its address does
/// not answer any more (file hosts hand out addresses that expire), read the
/// page again and carry on with the new one.
pub(crate) async fn refresh(mgr: &Arc<DownloadManager>, job: &Arc<Job>) -> Result<(), RunError> {
    let (page, url, headers, auth_host, total) = {
        let r = job.rec.lock().unwrap();
        let Some(page) = r.page.clone() else { return Ok(()) };
        (page, r.url.clone(), r.headers.clone(), r.auth_host.clone(), r.total_size)
    };
    let headers = with_referer(&headers, &page);
    let login = auth_host.as_deref().and_then(|k| mgr.login_for(k));
    match probe_typed(&mgr.client(), &url, &headers, login.as_ref()).await {
        Err(ProbeError::Status(s)) if !s.is_server_error() && s != reqwest::StatusCode::TOO_MANY_REQUESTS => {}
        // some hosts answer an expired address with a page instead of an error
        Ok(p) if is_page(p.content_type.as_deref()) => {}
        // it answers with the file, or the trouble is the connection: the download deals with that
        _ => return Ok(()),
    }
    let fresh = mgr
        .grab(&page, &headers, false)
        .await
        .map_err(|e| RunError::permanent(format!("The link has expired, and its page could not be read again: {e}")))?
        .file
        .ok_or_else(|| RunError::permanent("The link has expired, and its page no longer has a download button DownLite can follow"))?;
    if let (Some(old), Some(new)) = (total, fresh.total_size) {
        if old != new {
            return Err(RunError::permanent(format!(
                "The page now gives a different file ({new} bytes instead of {old}). Use Restart to download it from the beginning"
            )));
        }
    }
    {
        let mut r = job.rec.lock().unwrap();
        r.url = fresh.url;
        r.resumable = fresh.resumable;
        if r.total_size.is_none() {
            r.total_size = fresh.total_size;
        }
    }
    mgr.changed();
    mgr.save_records();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://host.example/abc123").unwrap()
    }
    fn found(html: &str) -> Vec<String> {
        candidates(html, &base()).into_iter().map(|u| u.to_string()).collect()
    }

    #[test]
    fn the_address_a_button_script_opens() {
        let html = r##"<html><head><title>Game.part01.rar</title></head><body>
            <a href="#" class="link-button" onclick="download()">DOWNLOAD</a>
            <span>Size: 2.0GB | Downloads: 418157</span>
            <script>
              function download() {
                window.open("https://host.example/dl/Zm9v_YmFy-123?sig=a\u0026t=9")
              }
            </script></body></html>"##;
        assert_eq!(found(html), ["https://host.example/dl/Zm9v_YmFy-123?sig=a&t=9"]);
        assert_eq!(page_title(html), "Game.part01.rar");
    }

    #[test]
    fn links_and_redirects_that_say_download() {
        let html = r#"<a href="/about">About</a>
            <a href="/files/setup.exe" download>Get it</a>
            <a class="btn" href="/get/77"><b>Download</b> now</a>
            <a href="/blog/how-to">How to install</a>
            <button id="download-btn" data-url="/d/99">Start</button>
            <script>if (x) { location.href = '/dl/55'; } window.location.replace("https:\/\/cdn.example\/f.zip");</script>
            <meta http-equiv="refresh" content="5; url=/wait/3">"#;
        let got = found(html);
        assert_eq!(got[0], "https://host.example/dl/55");
        assert!(got.contains(&"https://cdn.example/f.zip".to_string()));
        assert!(got.contains(&"https://host.example/files/setup.exe".to_string()));
        assert!(got.contains(&"https://host.example/get/77".to_string()));
        assert!(!got.iter().any(|u| u.contains("/about") || u.contains("/blog")));
        assert!(got.len() <= MAX_TRIES);
    }

    #[test]
    fn a_page_without_a_button_gives_nothing() {
        let html = r#"<a href="/">Home</a><a href="/contact">Contact</a>
            <script>var location_name = "x"; console.log(`${a}/dl/1`);</script>"#;
        assert!(found(html).is_empty());
    }

    #[test]
    fn the_links_of_a_list_page() {
        let mut html = String::from(r#"<nav><a href="/">Home</a><a href="/faq">FAQ</a></nav>
            <a href="https://twitter.com/site">Follow</a><a href="https://other.example/">Partner</a>
            <a href="/files/patch.zip">Patch</a>"#);
        for i in 1..=20 {
            html.push_str(&format!(r#"<a href="https://files.example/k{i}#Game.part{i:02}.rar">part {i}</a>"#));
        }
        for i in 1..=3 {
            html.push_str(&format!(r#"<a href="https://ads.example/c{i}">ad</a>"#));
        }
        html.push_str("<pre>https://mirror.example/a1\nhttps://mirror.example/a2</pre>");
        let got = page_links(&html, &Url::parse("https://site.example/game").unwrap());
        assert_eq!(got.iter().filter(|u| u.starts_with("https://files.example/k")).count(), 20);
        assert!(got[1].ends_with("#Game.part01.rar") || got[0].ends_with("#Game.part01.rar"));
        assert!(got.contains(&"https://site.example/files/patch.zip".to_string()));
        assert!(got.contains(&"https://mirror.example/a2".to_string()));
        assert!(!got.iter().any(|u| u.contains("twitter") || u.contains("/faq") || u.contains("other.example")));
    }

    #[test]
    fn the_name_after_the_hash() {
        assert_eq!(name_in_fragment("https://h.example/abc#Game.part01.rar").as_deref(), Some("Game.part01.rar"));
        assert_eq!(name_in_fragment("https://h.example/abc#section"), None);
        assert_eq!(name_in_fragment("https://h.example/abc"), None);
    }

    #[test]
    fn markup_is_read_whatever_its_shape() {
        let t = tags(r#"<!-- <a href="/no"> --><A HREF=/x/y class='a b' download><script>if (a<b) {}</script><p data-x="1 &amp; 2">"#);
        let names: Vec<&str> = t.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["a", "script", "p"]);
        assert_eq!((t[0].attr("href"), t[0].attr("class"), t[0].has("download")), (Some("/x/y"), Some("a b"), true));
        assert_eq!(t[2].attr("data-x"), Some("1 & 2"));
        assert!(tags("<a href=\"unterminated").len() <= 1);
        assert!(tags("text < more <").is_empty());
    }
}
