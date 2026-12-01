//! File checksums: SHA-256, SHA-1 and MD5, streamed in one pass over the file
//! so a multi-gigabyte download never sits in memory.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use md5::Md5;
use serde::Serialize;
use sha1::Sha1;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algo {
    Md5,
    Sha1,
    Sha256,
}

impl Algo {
    pub fn label(self) -> &'static str {
        match self {
            Algo::Md5 => "MD5",
            Algo::Sha1 => "SHA-1",
            Algo::Sha256 => "SHA-256",
        }
    }
}

/// Lower-case hex digests; a field is empty when that algorithm was not asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hashes {
    pub sha256: String,
    pub sha1: String,
    pub md5: String,
}

impl Hashes {
    pub fn get(&self, algo: Algo) -> &str {
        match algo {
            Algo::Md5 => &self.md5,
            Algo::Sha1 => &self.sha1,
            Algo::Sha256 => &self.sha256,
        }
    }
}

/// A pasted checksum: spaces, colons and a leading "sha256:" style tag are
/// ignored; the length says which algorithm it is. `None` when it is not hex
/// of 32, 40 or 64 digits.
pub fn parse_expected(input: &str) -> Option<(Algo, String)> {
    let mut s = input.trim();
    if let Some((tag, rest)) = s.split_once(':') {
        // a tag such as "sha256" has letters that are not hex digits ("a9:99:..." is a byte list)
        if tag.len() <= 8
            && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !tag.chars().all(|c| c.is_ascii_hexdigit())
            && rest.len() > 8
        {
            s = rest;
        }
    }
    let hex: String = s.chars().filter(|c| !c.is_whitespace() && *c != ':' && *c != '-').collect();
    if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let algo = match hex.len() {
        32 => Algo::Md5,
        40 => Algo::Sha1,
        64 => Algo::Sha256,
        _ => return None,
    };
    Some((algo, hex.to_ascii_lowercase()))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Hash the file. `only` limits the work to one algorithm; `progress` gets
/// (bytes done, total) after every chunk. Stops early with `Err("Cancelled")`
/// when `cancel` is set.
pub fn compute(
    path: &Path,
    only: Option<Algo>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, u64),
) -> Result<Hashes, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("Cannot open the file: {e}"))?;
    let total = file.metadata().map(|m| m.len()).unwrap_or(0);
    let want = |a: Algo| only.is_none_or(|o| o == a);
    let mut sha256 = want(Algo::Sha256).then(Sha256::new);
    let mut sha1 = want(Algo::Sha1).then(Sha1::new);
    let mut md5 = want(Algo::Md5).then(Md5::new);

    let mut buf = vec![0u8; 1024 * 1024];
    let mut done = 0u64;
    progress(0, total);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let n = file.read(&mut buf).map_err(|e| format!("Cannot read the file: {e}"))?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if let Some(h) = sha256.as_mut() {
            h.update(chunk);
        }
        if let Some(h) = sha1.as_mut() {
            h.update(chunk);
        }
        if let Some(h) = md5.as_mut() {
            h.update(chunk);
        }
        done += n as u64;
        progress(done, total.max(done));
    }
    Ok(Hashes {
        sha256: sha256.map(|h| hex(&h.finalize())).unwrap_or_default(),
        sha1: sha1.map(|h| hex(&h.finalize())).unwrap_or_default(),
        md5: md5.map(|h| hex(&h.finalize())).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_digests() {
        let dir = std::env::temp_dir().join(format!("downlite-cs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("abc.txt");
        std::fs::write(&f, b"abc").unwrap();
        let h = compute(&f, None, &AtomicBool::new(false), |_, _| {}).unwrap();
        assert_eq!(h.md5, "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(h.sha1, "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(h.sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let only = compute(&f, Some(Algo::Md5), &AtomicBool::new(false), |_, _| {}).unwrap();
        assert!(only.sha256.is_empty() && only.sha1.is_empty() && !only.md5.is_empty());
        let cancelled = compute(&f, None, &AtomicBool::new(true), |_, _| {});
        assert_eq!(cancelled.unwrap_err(), "Cancelled");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn expected_values() {
        let sha = "BA7816BF 8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        assert_eq!(parse_expected(sha).map(|(a, _)| a), Some(Algo::Sha256));
        assert_eq!(
            parse_expected("sha1:a9:99:3e:36:47:06:81:6a:ba:3e:25:71:78:50:c2:6c:9c:d0:d8:9d").map(|(a, h)| (a, h.len())),
            Some((Algo::Sha1, 40))
        );
        assert_eq!(parse_expected("900150983CD24FB0D6963F7D28E17F72").unwrap().1, "900150983cd24fb0d6963f7d28e17f72");
        assert!(parse_expected("not a hash").is_none());
        assert!(parse_expected("abcd").is_none());
        assert!(parse_expected("").is_none());
    }
}
