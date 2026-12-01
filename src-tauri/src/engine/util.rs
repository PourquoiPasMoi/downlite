use percent_encoding::percent_decode_str;

use super::model::{default_categories, Category, GENERAL};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PART_EXT: &str = "part";

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The server of an address as `host:port` (lower case, the port always
/// there), the key logins are kept under.
pub fn host_key(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url.trim()).ok()?;
    Some(format!("{}:{}", u.host_str()?.to_ascii_lowercase(), u.port_or_known_default()?))
}

/// Make a string safe to use as a Windows file name.
pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if trimmed.is_empty() {
        return "download".into();
    }
    // Reserved device names on Windows.
    let stem = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        return format!("_{trimmed}");
    }
    // Keep names reasonably short (NTFS limit is 255 UTF-16 units).
    if trimmed.chars().count() > 200 {
        let ext = Path::new(&trimmed)
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        let base: String = trimmed.chars().take(200 - ext.chars().count()).collect();
        return format!("{base}{ext}");
    }
    trimmed
}

/// Last non-empty path segment of a URL, percent-decoded.
pub fn filename_from_url(url: &reqwest::Url) -> Option<String> {
    let seg = url.path_segments()?.filter(|s| !s.is_empty()).last()?;
    let decoded = percent_decode_str(seg).decode_utf8_lossy().to_string();
    if decoded.trim().is_empty() {
        None
    } else {
        Some(decoded)
    }
}

/// Parse `Content-Disposition` for a file name (RFC 6266 / 5987).
pub fn parse_content_disposition(value: &str) -> Option<String> {
    let mut plain: Option<String> = None;
    for part in value.split(';').map(str::trim) {
        let lower = part.to_ascii_lowercase();
        if lower.starts_with("filename*=") {
            let v = &part["filename*=".len()..];
            let v = v.trim_matches('"');
            // charset'lang'value
            let encoded = v.splitn(3, '\'').nth(2).unwrap_or(v);
            let decoded = percent_decode_str(encoded).decode_utf8_lossy().to_string();
            if !decoded.is_empty() {
                return Some(decoded);
            }
        } else if lower.starts_with("filename=") {
            let v = part["filename=".len()..].trim().trim_matches('"');
            if !v.is_empty() {
                plain = Some(percent_decode_str(v).decode_utf8_lossy().to_string());
            }
        }
    }
    plain
}

/// Parse `Content-Range: bytes start-end/total`.
pub fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes")?.trim();
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    Some((start.trim().parse().ok()?, end.trim().parse().ok()?, total))
}

pub fn extension_for_mime(mime: &str) -> Option<&'static str> {
    let m = mime.split(';').next()?.trim().to_ascii_lowercase();
    Some(match m.as_str() {
        "application/zip" => "zip",
        "application/x-7z-compressed" => "7z",
        "application/vnd.rar" | "application/x-rar-compressed" => "rar",
        "application/gzip" => "gz",
        "application/pdf" => "pdf",
        "application/x-msdownload" | "application/vnd.microsoft.portable-executable" => "exe",
        "application/x-msi" => "msi",
        "application/vnd.android.package-archive" => "apk",
        "application/x-iso9660-image" => "iso",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "text/plain" => "txt",
        "application/json" => "json",
        _ => return None,
    })
}

/// The category a file belongs to, by extension: the first one in the list
/// that has it, or `None` for General.
pub fn classify<'a>(categories: &'a [Category], file_name: &str) -> Option<&'a Category> {
    let ext = Path::new(file_name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if ext.is_empty() {
        return None;
    }
    categories.iter().find(|c| c.extensions.iter().any(|e| *e == ext))
}

/// Category name with the built-in rules (what a fresh install uses).
pub fn category_for(file_name: &str) -> String {
    classify(&default_categories(), file_name).map(|c| c.name.clone()).unwrap_or_else(|| GENERAL.into())
}

/// `folder` inside `base`: a name makes a sub-folder, a full path is used as
/// it is, empty means `base` itself.
pub fn folder_path(base: &Path, folder: &str) -> PathBuf {
    let f = folder.trim();
    if f.is_empty() {
        base.to_path_buf()
    } else {
        base.join(f)
    }
}

/// Why a category folder cannot be used, if it cannot.
pub fn check_folder(folder: &str) -> Result<(), String> {
    let f = folder.trim();
    if f.is_empty() {
        return Ok(());
    }
    let p = Path::new(f);
    if p.is_absolute() || f.starts_with("\\\\") {
        return Ok(());
    }
    // Relative: a plain name or a short path below the download folder.
    if p.has_root() || f.contains(':') {
        return Err(format!("\"{f}\" is not a folder name or a full path like D:\\Videos"));
    }
    for part in f.split(['\\', '/']) {
        if part == ".." || part.chars().any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*') || c.is_control()) {
            return Err(format!("\"{f}\" is not a valid folder name"));
        }
    }
    Ok(())
}

/// Lower case, without a leading `*.` or dot; `None` when nothing is left.
pub fn normalize_ext(s: &str) -> Option<String> {
    let e: String = s
        .trim()
        .trim_start_matches(['*', '.'])
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'))
        .collect::<String>()
        .to_ascii_lowercase();
    (!e.is_empty()).then_some(e)
}

pub fn part_path(final_path: &Path) -> PathBuf {
    let mut s = final_path.as_os_str().to_owned();
    s.push(".");
    s.push(PART_EXT);
    PathBuf::from(s)
}

/// Pick `name`, or `name (1).ext`, `name (2).ext`... so neither the final file
/// nor its `.part` file already exists. `taken` holds names reserved by other
/// downloads in the same folder that have not been written yet.
pub fn unique_name(dir: &Path, name: &str, taken: &[String]) -> String {
    let p = Path::new(name);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| name.to_string());
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut candidate = name.to_string();
    let mut n = 1;
    loop {
        let full = dir.join(&candidate);
        let lower = candidate.to_lowercase();
        let clash = full.exists()
            || part_path(&full).exists()
            || taken.iter().any(|t| t.to_lowercase() == lower);
        if !clash {
            return candidate;
        }
        candidate = format!("{stem} ({n}){ext}");
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition() {
        assert_eq!(
            parse_content_disposition("attachment; filename=\"a b.zip\"").as_deref(),
            Some("a b.zip")
        );
        assert_eq!(
            parse_content_disposition("attachment; filename=x.zip; filename*=UTF-8''%C3%A9t%C3%A9.zip")
                .as_deref(),
            Some("été.zip")
        );
    }

    #[test]
    fn content_range() {
        assert_eq!(parse_content_range("bytes 0-0/1234"), Some((0, 0, Some(1234))));
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, 9, None)));
    }

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_filename("a:b?.txt"), "a_b_.txt");
        assert_eq!(sanitize_filename("con.txt"), "_con.txt");
        assert_eq!(sanitize_filename("  "), "download");
    }
}
