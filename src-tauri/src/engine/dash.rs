//! DASH manifests (.mpd), the plain static case: one period, a representation
//! made of a `SegmentTemplate` (with a timeline or a fixed duration), a
//! `SegmentList`, or a single file behind a `BaseURL`. Live manifests, several
//! periods and protected (`ContentProtection`) streams are refused with a
//! sentence the person can read.
//!
//! The manifest is read with a small XML reader of our own: MPDs are machine
//! written, and this keeps another crate out of the build.

use reqwest::Url;

use super::hls::{drm_message, LIVE_MESSAGE};

// ---------------------------------------------------------------- XML

#[derive(Debug, Clone, Default)]
pub struct Node {
    /// Without a namespace prefix.
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
    pub text: String,
}

impl Node {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    pub fn each<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |c| c.name == name)
    }
    pub fn first(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Read a well-formed XML document into a tree.
pub fn parse_xml(src: &str) -> Result<Node, String> {
    let bad = |m: &str| format!("The manifest is not valid XML ({m})");
    let b = src.as_bytes();
    let mut i = 0;
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    while i < b.len() {
        if b[i] != b'<' {
            let end = src[i..].find('<').map(|e| i + e).unwrap_or(b.len());
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&unescape(&src[i..end]));
            }
            i = end;
            continue;
        }
        let rest = &src[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->").ok_or_else(|| bad("unfinished comment"))? + 3;
        } else if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>").ok_or_else(|| bad("unfinished CDATA"))?;
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&rest[9..end]);
            }
            i += end + 3;
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            i += rest.find('>').ok_or_else(|| bad("unfinished declaration"))? + 1;
        } else if let Some(r) = rest.strip_prefix("</") {
            let end = r.find('>').ok_or_else(|| bad("unfinished end tag"))?;
            let node = stack.pop().ok_or_else(|| bad("unexpected end tag"))?;
            if node.name != local(r[..end].trim()) {
                return Err(bad("mismatched tags"));
            }
            i += 2 + end + 1;
            match stack.last_mut() {
                Some(parent) => parent.children.push(node),
                None => root = Some(node),
            }
        } else {
            // a start tag: find its end outside quotes
            let mut j = i + 1;
            let mut quote = 0u8;
            while j < b.len() {
                match (quote, b[j]) {
                    (0, b'"') | (0, b'\'') => quote = b[j],
                    (q, c) if q != 0 && c == q => quote = 0,
                    (0, b'>') => break,
                    _ => {}
                }
                j += 1;
            }
            if j >= b.len() {
                return Err(bad("unfinished tag"));
            }
            let inner = &src[i + 1..j];
            let (inner, empty) = match inner.strip_suffix('/') {
                Some(x) => (x, true),
                None => (inner, false),
            };
            let name_end = inner.find(char::is_whitespace).unwrap_or(inner.len());
            let mut node = Node { name: local(&inner[..name_end]).to_string(), ..Default::default() };
            let mut a = inner[name_end..].trim_start();
            while !a.is_empty() {
                let eq = a.find('=').ok_or_else(|| bad("attribute without a value"))?;
                let key = a[..eq].trim();
                let v = a[eq + 1..].trim_start();
                let q = v.chars().next().filter(|c| *c == '"' || *c == '\'').ok_or_else(|| bad("unquoted attribute"))?;
                let close = v[1..].find(q).ok_or_else(|| bad("unfinished attribute"))?;
                if !key.starts_with("xmlns") {
                    node.attrs.push((local(key).to_string(), unescape(&v[1..1 + close])));
                }
                a = v[close + 2..].trim_start();
            }
            i = j + 1;
            if empty {
                match stack.last_mut() {
                    Some(parent) => parent.children.push(node),
                    None => root = Some(node),
                }
            } else {
                if stack.len() > 64 {
                    return Err(bad("nested too deeply"));
                }
                stack.push(node);
            }
        }
    }
    if !stack.is_empty() {
        return Err(bad("unfinished element"));
    }
    root.ok_or_else(|| bad("empty"))
}

// ---------------------------------------------------------------- MPD

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Video,
    Audio,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// An init section (url, range) and the parts (url, range, seconds).
    Segments { init: Option<(String, Option<(u64, u64)>)>, parts: Vec<(String, Option<(u64, u64)>, f64)> },
    /// The whole stream is one file.
    Single(String),
}

#[derive(Debug, Clone)]
pub struct Rep {
    pub id: String,
    pub kind: Kind,
    pub bandwidth: u64,
    pub width: u32,
    pub height: u32,
    pub codecs: Option<String>,
    pub mime: String,
    pub lang: Option<String>,
    pub source: Source,
}

#[derive(Debug, Clone)]
pub struct Mpd {
    pub duration: f64,
    pub reps: Vec<Rep>,
}

/// "PT1H2M3.5S" -> seconds.
pub fn iso_duration(s: &str) -> Option<f64> {
    let s = s.trim().strip_prefix('P')?;
    let (date, time) = s.split_once('T').unwrap_or((s, ""));
    let mut total = 0.0;
    let mut num = String::new();
    for c in date.chars() {
        match c {
            '0'..='9' | '.' => num.push(c),
            'D' => total += num.parse::<f64>().ok()? * 86400.0,
            'W' => total += num.parse::<f64>().ok()? * 604800.0,
            'Y' | 'M' => return None, // years and months have no fixed length here
            _ => return None,
        }
        if c.is_ascii_alphabetic() {
            num.clear();
        }
    }
    for c in time.chars() {
        match c {
            '0'..='9' | '.' => num.push(c),
            'H' => {
                total += num.parse::<f64>().ok()? * 3600.0;
                num.clear();
            }
            'M' => {
                total += num.parse::<f64>().ok()? * 60.0;
                num.clear();
            }
            'S' => {
                total += num.parse::<f64>().ok()?;
                num.clear();
            }
            _ => return None,
        }
    }
    Some(total)
}

fn join(base: &str, r: &str) -> Result<String, String> {
    let b = Url::parse(base).map_err(|e| format!("The manifest address is not valid: {e}"))?;
    b.join(r.trim()).map(|u| u.to_string()).map_err(|e| format!("A link in the manifest is not valid: {e}"))
}

fn parse_range(s: &str) -> Option<(u64, u64)> {
    let (a, b) = s.trim().split_once('-')?;
    let (a, b): (u64, u64) = (a.parse().ok()?, b.parse().ok()?);
    (b >= a).then_some((a, b - a + 1))
}

/// `$Number%05d$`-style template.
fn fill(template: &str, id: &str, number: u64, bandwidth: u64, time: u64) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        let Some(j) = rest.find('$') else { break };
        let token = &rest[..j];
        rest = &rest[j + 1..];
        let (name, fmt) = token.split_once('%').map(|(n, f)| (n, Some(f))).unwrap_or((token, None));
        let value = match name {
            "" => {
                out.push('$');
                continue;
            }
            "RepresentationID" => {
                out.push_str(id);
                continue;
            }
            "Number" => number,
            "Bandwidth" => bandwidth,
            "Time" => time,
            _ => {
                out.push('$');
                out.push_str(token);
                out.push('$');
                continue;
            }
        };
        // %0Nd: zero-padded width
        let width = fmt.and_then(|f| f.trim_start_matches('0').strip_suffix('d')).and_then(|w| w.parse::<usize>().ok()).unwrap_or(0);
        out.push_str(&format!("{value:0width$}"));
    }
    out.push_str(rest);
    out
}

/// Attributes of a `SegmentTemplate` with the representation's winning over the set's.
fn merged<'a>(a: Option<&'a Node>, b: Option<&'a Node>, key: &str) -> Option<&'a str> {
    b.and_then(|n| n.attr(key)).or_else(|| a.and_then(|n| n.attr(key)))
}

pub fn parse(text: &str, mpd_url: &str) -> Result<Mpd, String> {
    let root = parse_xml(text)?;
    if root.name != "MPD" {
        return Err("This address is not a DASH manifest or an HLS playlist".into());
    }
    if root.attr("type") == Some("dynamic") {
        return Err(LIVE_MESSAGE.into());
    }
    let total = root.attr("mediaPresentationDuration").and_then(iso_duration);
    let periods: Vec<&Node> = root.each("Period").collect();
    if periods.len() != 1 {
        return Err(if periods.is_empty() {
            "The manifest has no content".into()
        } else {
            "This manifest has several periods (often chapters or ads). DASH with more than one period is not supported yet".into()
        });
    }
    let period = periods[0];
    let duration = period.attr("duration").and_then(iso_duration).or(total).unwrap_or(0.0);

    let protected = |n: &Node| n.first("ContentProtection").is_some();
    if protected(&root) || protected(period) {
        return Err(drm_message("ContentProtection in the manifest"));
    }

    let mut base = join(mpd_url, root.first("BaseURL").map(|b| b.text.trim()).unwrap_or(""))?;
    if let Some(b) = period.first("BaseURL") {
        base = join(&base, b.text.trim())?;
    }

    let mut reps = Vec::new();
    for set in period.each("AdaptationSet") {
        if protected(set) {
            return Err(drm_message("ContentProtection in the manifest"));
        }
        let set_mime = set.attr("mimeType").unwrap_or("");
        let set_base = match set.first("BaseURL") {
            Some(b) => join(&base, b.text.trim())?,
            None => base.clone(),
        };
        for rep in set.each("Representation") {
            if protected(rep) {
                return Err(drm_message("ContentProtection in the manifest"));
            }
            let mime = rep.attr("mimeType").unwrap_or(set_mime).to_string();
            let ctype = set.attr("contentType").unwrap_or("");
            let kind = if ctype == "video" || mime.starts_with("video/") {
                Kind::Video
            } else if ctype == "audio" || mime.starts_with("audio/") {
                Kind::Audio
            } else {
                continue; // subtitles, thumbnails
            };
            let id = rep.attr("id").unwrap_or("").to_string();
            let bandwidth: u64 = rep.attr("bandwidth").and_then(|b| b.parse().ok()).unwrap_or(0);
            let rep_base = match rep.first("BaseURL") {
                Some(b) => join(&set_base, b.text.trim())?,
                None => set_base.clone(),
            };
            let source = segments_of(set, rep, &rep_base, &id, bandwidth, duration)
                .map_err(|e| format!("Representation {id}: {e}"))?;
            reps.push(Rep {
                id,
                kind,
                bandwidth,
                width: rep.attr("width").or(set.attr("width")).and_then(|v| v.parse().ok()).unwrap_or(0),
                height: rep.attr("height").or(set.attr("height")).and_then(|v| v.parse().ok()).unwrap_or(0),
                codecs: rep.attr("codecs").or(set.attr("codecs")).map(str::to_string),
                mime,
                lang: set.attr("lang").map(str::to_string),
                source,
            });
        }
    }
    if !reps.iter().any(|r| r.kind == Kind::Video) && !reps.iter().any(|r| r.kind == Kind::Audio) {
        return Err("The manifest lists no video or audio".into());
    }
    Ok(Mpd { duration, reps })
}

fn segments_of(set: &Node, rep: &Node, base: &str, id: &str, bandwidth: u64, duration: f64) -> Result<Source, String> {
    let t_set = set.first("SegmentTemplate");
    let t_rep = rep.first("SegmentTemplate");
    if t_set.is_some() || t_rep.is_some() {
        let timescale: f64 = merged(t_set, t_rep, "timescale").and_then(|v| v.parse().ok()).filter(|v: &f64| *v > 0.0).unwrap_or(1.0);
        let start: u64 = merged(t_set, t_rep, "startNumber").and_then(|v| v.parse().ok()).unwrap_or(1);
        let media = merged(t_set, t_rep, "media").ok_or("the segment template has no media address")?;
        let init = merged(t_set, t_rep, "initialization")
            .map(|t| join(base, &fill(t, id, start, bandwidth, 0)).map(|u| (u, None)))
            .transpose()?;
        let timeline = t_rep.and_then(|t| t.first("SegmentTimeline")).or_else(|| t_set.and_then(|t| t.first("SegmentTimeline")));
        let mut parts = Vec::new();
        let limit = 200_000;
        if let Some(tl) = timeline {
            let mut time: u64 = 0;
            let mut number = start;
            for s in tl.each("S") {
                let d: u64 = s.attr("d").and_then(|v| v.parse().ok()).filter(|d| *d > 0).ok_or("a timeline entry has no duration")?;
                if let Some(t) = s.attr("t").and_then(|v| v.parse().ok()) {
                    time = t;
                }
                let r: i64 = s.attr("r").and_then(|v| v.parse().ok()).unwrap_or(0);
                let repeats = if r >= 0 {
                    r as u64 + 1
                } else if duration > 0.0 {
                    // r=-1: until the end of the period
                    (((duration * timescale) as u64).saturating_sub(time) / d).max(1)
                } else {
                    return Err("a repeating timeline entry needs the length of the video".into());
                };
                for _ in 0..repeats {
                    parts.push((join(base, &fill(media, id, number, bandwidth, time))?, None, d as f64 / timescale));
                    time += d;
                    number += 1;
                    if parts.len() > limit {
                        return Err("too many parts".into());
                    }
                }
            }
        } else {
            let d: f64 = merged(t_set, t_rep, "duration").and_then(|v| v.parse().ok()).filter(|d: &f64| *d > 0.0).ok_or("the segment template has no duration")?;
            let seconds = d / timescale;
            if duration <= 0.0 {
                return Err("the length of the video is not in the manifest".into());
            }
            let count = (duration / seconds).ceil() as u64;
            if count == 0 || count as usize > limit {
                return Err("the number of parts is not usable".into());
            }
            for n in 0..count {
                let time = (n as f64 * d) as u64;
                parts.push((join(base, &fill(media, id, start + n, bandwidth, time))?, None, seconds));
            }
        }
        if parts.is_empty() {
            return Err("it has no parts".into());
        }
        return Ok(Source::Segments { init, parts });
    }

    let list = rep.first("SegmentList").or_else(|| set.first("SegmentList"));
    if let Some(list) = list {
        let timescale: f64 = list.attr("timescale").and_then(|v| v.parse().ok()).filter(|v: &f64| *v > 0.0).unwrap_or(1.0);
        let seconds = list.attr("duration").and_then(|v| v.parse::<f64>().ok()).map(|d| d / timescale).unwrap_or(0.0);
        let init = match list.first("Initialization") {
            Some(i) => {
                let url = i.attr("sourceURL").map(|u| join(base, u)).unwrap_or_else(|| Ok(base.to_string()))?;
                Some((url, i.attr("range").and_then(parse_range)))
            }
            None => None,
        };
        let mut parts = Vec::new();
        for s in list.each("SegmentURL") {
            let url = s.attr("media").map(|u| join(base, u)).unwrap_or_else(|| Ok(base.to_string()))?;
            parts.push((url, s.attr("mediaRange").and_then(parse_range), seconds));
        }
        if parts.is_empty() {
            return Err("its segment list is empty".into());
        }
        return Ok(Source::Segments { init, parts });
    }

    // a representation that is one file: BaseURL (+ SegmentBase for the index)
    if rep.first("BaseURL").is_some() || rep.first("SegmentBase").is_some() || set.first("SegmentBase").is_some() {
        return Ok(Source::Single(base.to_string()));
    }
    Err("it does not say where its video is".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_basics() {
        let n = parse_xml(r#"<?xml version="1.0"?><!-- c --><a xmlns="u" x:k='1 &amp; 2'><b/><c>t&lt;<![CDATA[<raw>]]></c></a>"#).unwrap();
        assert_eq!(n.name, "a");
        assert_eq!(n.attr("k"), Some("1 & 2"));
        assert_eq!(n.children.len(), 2);
        assert_eq!(n.first("c").unwrap().text, "t<<raw>");
        assert!(parse_xml("<a><b></a>").is_err());
        assert!(parse_xml("<a>").is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(iso_duration("PT1H2M3.5S"), Some(3723.5));
        assert_eq!(iso_duration("PT30S"), Some(30.0));
        assert_eq!(iso_duration("P1DT1H"), Some(90000.0));
        assert_eq!(iso_duration("nonsense"), None);
    }

    #[test]
    fn templates() {
        assert_eq!(fill("seg-$RepresentationID$-$Number%05d$.m4s?t=$Time$", "v1", 7, 100, 90), "seg-v1-00007.m4s?t=90");
        assert_eq!(fill("a$$b", "x", 1, 1, 1), "a$b");
    }

    const TEMPLATE_MPD: &str = r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT20S">
 <BaseURL>media/</BaseURL>
 <Period>
  <AdaptationSet mimeType="video/mp4" contentType="video">
   <SegmentTemplate timescale="1000" duration="4000" startNumber="1" initialization="$RepresentationID$/init.mp4" media="$RepresentationID$/s$Number$.m4s"/>
   <Representation id="v1" bandwidth="800000" width="640" height="360" codecs="avc1.4d401e"/>
   <Representation id="v2" bandwidth="2400000" width="1280" height="720" codecs="avc1.4d401f"/>
  </AdaptationSet>
  <AdaptationSet mimeType="audio/mp4" lang="en">
   <Representation id="a1" bandwidth="128000" codecs="mp4a.40.2">
    <SegmentTemplate timescale="48000" initialization="a/init.mp4" media="a/$Time$.m4s">
     <SegmentTimeline><S t="0" d="192000" r="3"/><S d="96000"/></SegmentTimeline>
    </SegmentTemplate>
   </Representation>
  </AdaptationSet>
  <AdaptationSet mimeType="video/mp4" contentType="video">
   <Representation id="whole" bandwidth="1"><BaseURL>whole.mp4</BaseURL></Representation>
  </AdaptationSet>
 </Period>
</MPD>"#;

    #[test]
    fn template_timeline_and_single_file() {
        let m = parse(TEMPLATE_MPD, "https://cdn.example.com/x/manifest.mpd").unwrap();
        assert_eq!(m.duration, 20.0);
        assert_eq!(m.reps.len(), 4);
        let v2 = &m.reps[1];
        assert_eq!((v2.id.as_str(), v2.kind, v2.height, v2.bandwidth), ("v2", Kind::Video, 720, 2_400_000));
        let Source::Segments { init, parts } = &v2.source else { panic!() };
        assert_eq!(init.as_ref().unwrap().0, "https://cdn.example.com/x/media/v2/init.mp4");
        assert_eq!(parts.len(), 5, "20 s in 4 s parts");
        assert_eq!(parts[0].0, "https://cdn.example.com/x/media/v2/s1.m4s");
        assert_eq!(parts[4].0, "https://cdn.example.com/x/media/v2/s5.m4s");
        assert!((parts[0].2 - 4.0).abs() < 1e-9);
        let a1 = &m.reps[2];
        assert_eq!((a1.kind, a1.lang.as_deref()), (Kind::Audio, Some("en")));
        let Source::Segments { parts, .. } = &a1.source else { panic!() };
        assert_eq!(parts.len(), 5, "r=3 makes four, plus one more");
        assert_eq!(parts[1].0, "https://cdn.example.com/x/media/a/192000.m4s");
        assert_eq!(parts[4].0, "https://cdn.example.com/x/media/a/768000.m4s");
        assert!((parts[4].2 - 2.0).abs() < 1e-9);
        assert_eq!(m.reps[3].source, Source::Single("https://cdn.example.com/x/media/whole.mp4".into()));
    }

    #[test]
    fn segment_list_with_ranges() {
        let text = r#"<MPD type="static" mediaPresentationDuration="PT8S"><Period><AdaptationSet mimeType="video/mp4">
          <Representation id="r" bandwidth="5"><BaseURL>file.mp4</BaseURL>
            <SegmentList timescale="1" duration="4"><Initialization range="0-99"/>
              <SegmentURL mediaRange="100-599"/><SegmentURL mediaRange="600-999"/></SegmentList>
          </Representation></AdaptationSet></Period></MPD>"#;
        let m = parse(text, "https://h/m.mpd").unwrap();
        let Source::Segments { init, parts } = &m.reps[0].source else { panic!() };
        assert_eq!(init.as_ref().unwrap(), &("https://h/file.mp4".to_string(), Some((0, 100))));
        assert_eq!(parts[0], ("https://h/file.mp4".to_string(), Some((100, 500)), 4.0));
        assert_eq!(parts[1].1, Some((600, 400)));
    }

    #[test]
    fn live_protected_and_multi_period_are_refused() {
        let live = r#"<MPD type="dynamic"><Period/></MPD>"#;
        assert!(parse(live, "https://h/m.mpd").unwrap_err().contains("live stream"));
        let drm = r#"<MPD type="static"><Period duration="PT4S"><AdaptationSet mimeType="video/mp4"><ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/><Representation id="a" bandwidth="1"><BaseURL>a.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"#;
        let e = parse(drm, "https://h/m.mpd").unwrap_err();
        assert!(e.contains("protected") && e.contains("does not try to get around"), "{e}");
        let two = r#"<MPD type="static"><Period duration="PT4S"/><Period duration="PT4S"/></MPD>"#;
        assert!(parse(two, "https://h/m.mpd").unwrap_err().contains("not supported yet"));
    }
}
