//! HLS playlists (RFC 8216): master playlists with their qualities and audio
//! renditions, and media playlists with their segments. Only the parts a
//! plain download needs are read. Streams that are protected (anything but
//! AES-128 with a key in the playlist) and live streams are refused with a
//! sentence the person can read.

use reqwest::Url;

/// What a variant stream of a master playlist says about itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    /// The media playlist, absolute.
    pub url: String,
    pub bandwidth: u64,
    pub resolution: Option<(u32, u32)>,
    pub codecs: Option<String>,
    pub frame_rate: Option<f32>,
    /// `AUDIO="group"`: where the sound is when it is not in the video.
    pub audio_group: Option<String>,
}

/// An `EXT-X-MEDIA` audio entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendition {
    pub group: String,
    pub name: String,
    pub language: Option<String>,
    /// The media playlist of the audio; None when the sound is muxed into the video.
    pub url: Option<String>,
    pub default: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Master {
    pub variants: Vec<Variant>,
    pub audio: Vec<Rendition>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    pub uri: String,
    /// Explicit IV; otherwise the segment's media sequence number is used.
    pub iv: Option<[u8; 16]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaSegment {
    pub url: String,
    pub duration: f64,
    /// (offset, length) of a byte range of the resource.
    pub range: Option<(u64, u64)>,
    /// Index into `Media::keys`.
    pub key: Option<usize>,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Map {
    pub url: String,
    pub range: Option<(u64, u64)>,
    pub key: Option<usize>,
    /// Media sequence number of the first segment the map belongs to.
    pub seq: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Media {
    pub segments: Vec<MediaSegment>,
    pub keys: Vec<Key>,
    pub init: Option<Map>,
    /// `EXT-X-ENDLIST` is there: the video is complete.
    pub ended: bool,
}

impl Media {
    pub fn duration(&self) -> f64 {
        self.segments.iter().map(|s| s.duration).sum()
    }
}

#[derive(Debug, Clone)]
pub enum Playlist {
    Master(Master),
    Media(Media),
}

/// `KEY=value,KEY2="quoted, value"` -> pairs with upper-case keys and unquoted values.
pub fn attributes(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i] == ',' || b[i].is_whitespace()) {
            i += 1;
        }
        let ks = i;
        while i < b.len() && b[i] != '=' && b[i] != ',' {
            i += 1;
        }
        let key: String = b[ks..i].iter().collect::<String>().trim().to_ascii_uppercase();
        if i >= b.len() || b[i] != '=' {
            continue; // a lone word: no value
        }
        i += 1;
        let mut val = String::new();
        if i < b.len() && b[i] == '"' {
            i += 1;
            while i < b.len() && b[i] != '"' {
                val.push(b[i]);
                i += 1;
            }
            i += 1;
        } else {
            while i < b.len() && b[i] != ',' {
                val.push(b[i]);
                i += 1;
            }
            val = val.trim().to_string();
        }
        if !key.is_empty() {
            out.push((key, val));
        }
    }
    out
}

fn attr<'a>(list: &'a [(String, String)], key: &str) -> Option<&'a str> {
    list.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn parse_iv(s: &str) -> Option<[u8; 16]> {
    let hex = s.trim().strip_prefix("0x").or_else(|| s.trim().strip_prefix("0X"))?;
    if hex.is_empty() || hex.len() > 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let padded = format!("{hex:0>32}");
    let mut iv = [0u8; 16];
    for (i, b) in iv.iter_mut().enumerate() {
        *b = u8::from_str_radix(&padded[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(iv)
}

/// "length@offset" (offset optional).
fn parse_range(s: &str) -> Option<(Option<u64>, u64)> {
    let (len, off) = match s.trim().split_once('@') {
        Some((l, o)) => (l, Some(o.trim().parse().ok()?)),
        None => (s.trim(), None),
    };
    Some((off, len.trim().parse().ok()?))
}

fn resolve(base: &Url, r: &str) -> Result<String, String> {
    base.join(r.trim()).map(|u| u.to_string()).map_err(|e| format!("A link in the playlist is not valid: {e}"))
}

/// The sentence for a stream that is protected.
pub fn drm_message(what: &str) -> String {
    format!(
        "This video is protected ({what}). DownLite does not download protected streams, and does not try to get around the protection"
    )
}

pub const LIVE_MESSAGE: &str =
    "This is a live stream: it has no end yet. DownLite saves finished videos only. Try again once the broadcast is over and it is available as a recording";

/// Read a playlist. `base` is the address it was fetched from (after redirects).
pub fn parse(text: &str, base: &Url) -> Result<Playlist, String> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err("This address is not an HLS playlist".into());
    }
    let body: Vec<&str> = text.lines().map(str::trim).collect();
    if body.iter().any(|l| l.starts_with("#EXT-X-STREAM-INF")) {
        parse_master(&body, base).map(Playlist::Master)
    } else {
        parse_media(&body, base).map(Playlist::Media)
    }
}

fn parse_master(lines: &[&str], base: &Url) -> Result<Master, String> {
    let mut m = Master::default();
    let mut pending: Option<Vec<(String, String)>> = None;
    for line in lines {
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending = Some(attributes(rest));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            let a = attributes(rest);
            if attr(&a, "TYPE") != Some("AUDIO") {
                continue;
            }
            m.audio.push(Rendition {
                group: attr(&a, "GROUP-ID").unwrap_or("").to_string(),
                name: attr(&a, "NAME").unwrap_or("Audio").to_string(),
                language: attr(&a, "LANGUAGE").map(str::to_string),
                url: match attr(&a, "URI") {
                    Some(u) if !u.is_empty() => Some(resolve(base, u)?),
                    _ => None,
                },
                default: attr(&a, "DEFAULT") == Some("YES"),
            });
        } else if !line.starts_with('#') {
            if let Some(a) = pending.take() {
                let resolution = attr(&a, "RESOLUTION").and_then(|r| {
                    let (w, h) = r.split_once(['x', 'X'])?;
                    Some((w.parse().ok()?, h.parse().ok()?))
                });
                m.variants.push(Variant {
                    url: resolve(base, line)?,
                    bandwidth: attr(&a, "AVERAGE-BANDWIDTH")
                        .or_else(|| attr(&a, "BANDWIDTH"))
                        .and_then(|b| b.parse().ok())
                        .unwrap_or(0),
                    resolution,
                    codecs: attr(&a, "CODECS").map(str::to_string),
                    frame_rate: attr(&a, "FRAME-RATE").and_then(|f| f.parse().ok()),
                    audio_group: attr(&a, "AUDIO").map(str::to_string),
                });
            }
        }
    }
    if m.variants.is_empty() {
        return Err("The playlist lists no video".into());
    }
    Ok(m)
}

/// Turn a key tag into a key, or refuse a protection DownLite does not touch.
fn read_key(a: &[(String, String)], base: &Url) -> Result<Option<Key>, String> {
    let method = attr(a, "METHOD").unwrap_or("NONE").to_ascii_uppercase();
    if method == "NONE" {
        return Ok(None);
    }
    if method != "AES-128" {
        return Err(drm_message(&method));
    }
    if let Some(f) = attr(a, "KEYFORMAT") {
        if !f.eq_ignore_ascii_case("identity") {
            return Err(drm_message(f));
        }
    }
    let uri = attr(a, "URI").filter(|u| !u.is_empty()).ok_or("The playlist has an encryption tag without a key address")?;
    let uri = resolve(base, uri)?;
    if !uri.starts_with("http://") && !uri.starts_with("https://") {
        return Err(drm_message("the key is handed out by the player, not by a web address"));
    }
    Ok(Some(Key { uri, iv: attr(a, "IV").and_then(parse_iv) }))
}

fn parse_media(lines: &[&str], base: &Url) -> Result<Media, String> {
    let mut m = Media::default();
    let mut seq: u64 = 0;
    let mut cur_key: Option<usize> = None;
    let mut dur = 0.0f64;
    let mut range: Option<(Option<u64>, u64)> = None;
    // the end of the previous byte range, per resource, for "length" without "@offset"
    let mut last_end: Option<(String, u64)> = None;
    for line in lines {
        if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            seq = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            dur = v.split(',').next().and_then(|d| d.trim().parse().ok()).unwrap_or(0.0);
        } else if let Some(v) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            range = parse_range(v);
        } else if let Some(v) = line.strip_prefix("#EXT-X-KEY:") {
            cur_key = match read_key(&attributes(v), base)? {
                Some(k) => {
                    let idx = m.keys.iter().position(|x| *x == k).unwrap_or_else(|| {
                        m.keys.push(k);
                        m.keys.len() - 1
                    });
                    Some(idx)
                }
                None => None,
            };
        } else if let Some(v) = line.strip_prefix("#EXT-X-MAP:") {
            let a = attributes(v);
            let uri = attr(&a, "URI").ok_or("The playlist has an initialisation section without an address")?;
            let url = resolve(base, uri)?;
            let r = attr(&a, "BYTERANGE").and_then(parse_range).map(|(off, len)| (off.unwrap_or(0), len));
            let map = Map { url, range: r, key: cur_key, seq: seq + m.segments.len() as u64 };
            match &m.init {
                None => m.init = Some(map),
                Some(old) if old.url == map.url && old.range == map.range => {}
                Some(_) => return Err("This stream changes its format part-way, which DownLite cannot join into one file".into()),
            }
        } else if line.starts_with("#EXT-X-ENDLIST") {
            m.ended = true;
        } else if !line.starts_with('#') {
            let url = resolve(base, line)?;
            let r = range.take().map(|(off, len)| {
                let off = off.unwrap_or_else(|| match &last_end {
                    Some((u, e)) if *u == url => *e,
                    _ => 0,
                });
                last_end = Some((url.clone(), off + len));
                (off, len)
            });
            m.segments.push(MediaSegment { url, duration: dur, range: r, key: cur_key, seq: seq + m.segments.len() as u64 });
            dur = 0.0;
        }
    }
    if m.segments.is_empty() {
        return Err("The playlist has no video parts".into());
    }
    if !m.ended {
        return Err(LIVE_MESSAGE.into());
    }
    Ok(m)
}

/// The 16 bytes AES-128 uses as IV for a segment: the one in the key tag, or
/// the media sequence number, big-endian.
pub fn iv_for(key: &Key, seq: u64) -> [u8; 16] {
    key.iv.unwrap_or_else(|| {
        let mut iv = [0u8; 16];
        iv[8..].copy_from_slice(&seq.to_be_bytes());
        iv
    })
}

/// File name extension the joined file should have, from what the playlist shows.
pub fn extension_of(m: &Media, audio_only: bool) -> &'static str {
    let name = |u: &str| {
        let path = Url::parse(u).map(|u| u.path().to_ascii_lowercase()).unwrap_or_default();
        path.rsplit('.').next().unwrap_or("").to_string()
    };
    let ext = m.segments.first().map(|s| name(&s.url)).unwrap_or_default();
    if m.init.is_some() || matches!(ext.as_str(), "m4s" | "mp4" | "m4v" | "cmfv" | "m4a" | "cmfa") {
        return if audio_only { "m4a" } else { "mp4" };
    }
    match ext.as_str() {
        "aac" => "aac",
        "mp3" => "mp3",
        "ac3" => "ac3",
        _ => "ts",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://cdn.example.com/v/master.m3u8").unwrap()
    }

    #[test]
    fn attribute_lists_with_quotes_and_commas() {
        let a = attributes(r#"BANDWIDTH=800000,CODECS="avc1.4d401f,mp4a.40.2",RESOLUTION=640x360,AUDIO="aud""#);
        assert_eq!(attr(&a, "BANDWIDTH"), Some("800000"));
        assert_eq!(attr(&a, "CODECS"), Some("avc1.4d401f,mp4a.40.2"));
        assert_eq!(attr(&a, "RESOLUTION"), Some("640x360"));
        assert_eq!(attr(&a, "AUDIO"), Some("aud"));
    }

    #[test]
    fn master_playlist_with_audio_renditions() {
        let text = "#EXTM3U\n#EXT-X-VERSION:6\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/en.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",NAME=\"Sub\",URI=\"sub.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2000000,AVERAGE-BANDWIDTH=1800000,RESOLUTION=1280x720,CODECS=\"avc1,mp4a\",AUDIO=\"aud\"\nv720/index.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,AUDIO=\"aud\"\nhttps://other.example.com/v360.m3u8\n";
        let Playlist::Master(m) = parse(text, &base()).unwrap() else { panic!("master expected") };
        assert_eq!(m.variants.len(), 2);
        assert_eq!(m.variants[0].url, "https://cdn.example.com/v/v720/index.m3u8");
        assert_eq!(m.variants[0].bandwidth, 1_800_000);
        assert_eq!(m.variants[0].resolution, Some((1280, 720)));
        assert_eq!(m.variants[1].url, "https://other.example.com/v360.m3u8");
        assert_eq!(m.audio.len(), 1, "subtitles are not audio");
        assert_eq!(m.audio[0].url.as_deref(), Some("https://cdn.example.com/v/audio/en.m3u8"));
        assert!(m.audio[0].default);
    }

    #[test]
    fn media_playlist_with_keys_ranges_and_map() {
        let text = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n\
            #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"800@0\"\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\",IV=0x000102030405060708090A0B0C0D0E0F\n\
            #EXTINF:4.0,\n#EXT-X-BYTERANGE:1000@800\nmedia.mp4\n\
            #EXTINF:4.0,\n#EXT-X-BYTERANGE:500\nmedia.mp4\n\
            #EXT-X-KEY:METHOD=NONE\n#EXTINF:2.5,\nlast.m4s\n#EXT-X-ENDLIST\n";
        let Playlist::Media(m) = parse(text, &base()).unwrap() else { panic!("media expected") };
        assert!(m.ended);
        assert_eq!(m.segments.len(), 3);
        assert_eq!(m.segments[0].range, Some((800, 1000)));
        assert_eq!(m.segments[1].range, Some((1800, 500)), "no offset: continues where the last range ended");
        assert_eq!(m.segments[2].range, None);
        assert_eq!((m.segments[0].seq, m.segments[2].seq), (7, 9));
        assert_eq!(m.segments[0].key, Some(0));
        assert_eq!(m.segments[2].key, None);
        assert_eq!(m.keys[0].uri, "https://cdn.example.com/v/k.bin");
        assert_eq!(m.keys[0].iv.unwrap()[15], 0x0f);
        assert_eq!(m.init.as_ref().unwrap().range, Some((0, 800)));
        assert!((m.duration() - 10.5).abs() < 1e-9);
        assert_eq!(extension_of(&m, false), "mp4");
        assert_eq!(extension_of(&m, true), "m4a");
    }

    #[test]
    fn iv_comes_from_the_sequence_number_when_the_tag_has_none() {
        let k = Key { uri: "x".into(), iv: None };
        let iv = iv_for(&k, 0x0102);
        assert_eq!(&iv[..14], &[0u8; 14]);
        assert_eq!(&iv[14..], &[1, 2]);
        let k = Key { uri: "x".into(), iv: Some([9; 16]) };
        assert_eq!(iv_for(&k, 5), [9; 16]);
    }

    #[test]
    fn a_live_playlist_is_refused() {
        let text = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\na.ts\n#EXTINF:4,\nb.ts\n";
        let e = parse(text, &base()).unwrap_err();
        assert!(e.contains("live stream"), "{e}");
    }

    #[test]
    fn protected_streams_are_refused() {
        for key in [
            "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://abc\",KEYFORMAT=\"com.apple.streamingkeydelivery\"",
            "#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"",
        ] {
            let text = format!("#EXTM3U\n{key}\n#EXTINF:4,\na.ts\n#EXT-X-ENDLIST\n");
            let e = parse(&text, &base()).unwrap_err();
            assert!(e.contains("protected") && e.contains("does not try to get around"), "{e}");
        }
    }

    #[test]
    fn not_a_playlist() {
        assert!(parse("<html></html>", &base()).is_err());
        assert!(parse("#EXTM3U\n#EXT-X-ENDLIST\n", &base()).is_err(), "no segments");
    }

    #[test]
    fn a_changing_init_section_is_refused() {
        let text = "#EXTM3U\n#EXT-X-MAP:URI=\"a.mp4\"\n#EXTINF:4,\n1.m4s\n#EXT-X-MAP:URI=\"b.mp4\"\n#EXTINF:4,\n2.m4s\n#EXT-X-ENDLIST\n";
        assert!(parse(text, &base()).unwrap_err().contains("changes its format"));
    }
}
