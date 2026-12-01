//! Joins a picture track and a sound track into one ordinary MP4, with no
//! other program.
//!
//! Video sites keep the picture and the sound in two files, each a
//! "fragmented" MP4: a header (`moov`) that describes the track, then many
//! small pieces (`moof` + `mdat`), each with its own list of samples. This
//! module reads those lists, and writes one plain MP4: a single index at the
//! front (so players can seek at once and Windows shows the length), then the
//! samples of both tracks, interleaved a second at a time. Nothing is decoded
//! or re-encoded: the bytes of every sample are copied as they are.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

/// A header or an index bigger than this is not one.
const MAX_BOX: u64 = 64 * 1024 * 1024;
/// Seconds of one track written before the other gets its turn.
const INTERLEAVE: f64 = 1.0;
const MOVIE_TIMESCALE: u64 = 1000;

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    d.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}
fn u64_at(d: &[u8], at: usize) -> Option<u64> {
    d.get(at..at + 8).map(|b| u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

/// The boxes directly inside `data`: (type, payload).
fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= data.len() {
        let size = u32_at(data, at).unwrap_or(0) as u64;
        let kind = [data[at + 4], data[at + 5], data[at + 6], data[at + 7]];
        let (head, size) = match size {
            0 => (8usize, (data.len() - at) as u64),
            1 => match u64_at(data, at + 8) {
                Some(s) => (16usize, s),
                None => break,
            },
            s => (8usize, s),
        };
        if size < head as u64 || at as u64 + size > data.len() as u64 {
            break;
        }
        out.push((kind, &data[at + head..at + size as usize]));
        at += size as usize;
    }
    out
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).into_iter().find(|(k, _)| k == kind).map(|(_, p)| p)
}

fn path<'a>(mut data: &'a [u8], kinds: &[&[u8; 4]]) -> Option<&'a [u8]> {
    for k in kinds {
        data = child(data, k)?;
    }
    Some(data)
}

fn make(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(payload.len() + 8);
    b.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
    b.extend_from_slice(kind);
    b.extend_from_slice(payload);
    b
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    offset: u64,
    size: u32,
    dur: u32,
    cts: i32,
    sync: bool,
}

struct Track {
    /// What is inside the source's `trak` box.
    trak: Vec<u8>,
    id: u32,
    timescale: u32,
    sound: bool,
    /// Where playing starts in the track's own time, when the source says so.
    edit_start: Option<u64>,
    first_dts: u64,
    samples: Vec<Sample>,
    // sample defaults from `trex`
    def_dur: u32,
    def_size: u32,
    def_flags: u32,
}

fn bad(what: &str) -> String {
    format!("The downloaded track could not be read ({what})")
}

fn read_track<R: Read + Seek>(r: &mut R) -> Result<Track, String> {
    let io = |e: io::Error| format!("Cannot read the downloaded track: {e}");
    let end = r.seek(SeekFrom::End(0)).map_err(io)?;
    let mut at = 0u64;
    let mut track: Option<Track> = None;
    let mut next_dts = 0u64;
    while at + 8 <= end {
        r.seek(SeekFrom::Start(at)).map_err(io)?;
        let mut head = [0u8; 16];
        r.read_exact(&mut head[..8]).map_err(io)?;
        if at == 0 && head[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
            return Err("This format is WebM, which DownLite cannot join into one file. Choose an MP4 quality".into());
        }
        let kind = [head[4], head[5], head[6], head[7]];
        let (head_len, size) = match u32_at(&head, 0).unwrap_or(0) as u64 {
            0 => (8u64, end - at),
            1 => {
                r.read_exact(&mut head[8..16]).map_err(io)?;
                (16u64, u64_at(&head, 8).unwrap_or(0))
            }
            s => (8u64, s),
        };
        if size < head_len || at + size > end {
            // a file cut short: what came before it still counts
            if track.as_ref().is_some_and(|t| !t.samples.is_empty()) && &kind == b"mdat" {
                return Err(bad("the file is cut short"));
            }
            break;
        }
        if &kind == b"moov" || &kind == b"moof" {
            if size > MAX_BOX {
                return Err(bad("an index is far too large"));
            }
            let mut body = vec![0u8; (size - head_len) as usize];
            r.read_exact(&mut body).map_err(io)?;
            if &kind == b"moov" {
                track = Some(read_moov(&body)?);
            } else if let Some(t) = track.as_mut() {
                read_moof(&body, at, t, &mut next_dts)?;
            }
        }
        at += size;
    }
    let t = track.ok_or_else(|| bad("it is not an MP4"))?;
    if t.samples.is_empty() {
        return Err(bad("it holds no picture or sound"));
    }
    Ok(t)
}

fn read_moov(moov: &[u8]) -> Result<Track, String> {
    let trak = child(moov, b"trak").ok_or_else(|| bad("no track"))?;
    let tkhd = child(trak, b"tkhd").ok_or_else(|| bad("no track header"))?;
    let id = if tkhd.first() == Some(&1) { u32_at(tkhd, 20) } else { u32_at(tkhd, 12) }.ok_or_else(|| bad("track header"))?;
    let mdhd = path(trak, &[b"mdia", b"mdhd"]).ok_or_else(|| bad("no media header"))?;
    let timescale = if mdhd.first() == Some(&1) { u32_at(mdhd, 20) } else { u32_at(mdhd, 12) }.filter(|t| *t > 0).ok_or_else(|| bad("media header"))?;
    let hdlr = path(trak, &[b"mdia", b"hdlr"]).ok_or_else(|| bad("no handler"))?;
    let sound = hdlr.get(8..12) == Some(b"soun");
    path(trak, &[b"mdia", b"minf", b"stbl", b"stsd"]).ok_or_else(|| bad("no sample description"))?;
    // the first edit that is not an empty one says where playing starts
    let mut edit_start = None;
    if let Some(elst) = path(trak, &[b"edts", b"elst"]) {
        let v1 = elst.first() == Some(&1);
        let n = u32_at(elst, 4).unwrap_or(0) as usize;
        let step = if v1 { 20 } else { 12 };
        for i in 0..n.min(16) {
            let e = 8 + i * step;
            let media_time = if v1 { u64_at(elst, e + 8).map(|v| v as i64) } else { u32_at(elst, e + 4).map(|v| v as i32 as i64) };
            match media_time {
                Some(t) if t >= 0 => {
                    edit_start = Some(t as u64);
                    break;
                }
                Some(_) => continue,
                None => break,
            }
        }
    }
    let (mut def_dur, mut def_size, mut def_flags) = (0, 0, 0);
    if let Some(mvex) = child(moov, b"mvex") {
        for (k, trex) in boxes(mvex) {
            if &k == b"trex" && u32_at(trex, 4) == Some(id) {
                def_dur = u32_at(trex, 12).unwrap_or(0);
                def_size = u32_at(trex, 16).unwrap_or(0);
                def_flags = u32_at(trex, 20).unwrap_or(0);
            }
        }
    }
    Ok(Track { trak: trak.to_vec(), id, timescale, sound, edit_start, first_dts: 0, samples: Vec::new(), def_dur, def_size, def_flags })
}

/// The samples one `moof` lists, added to the track. `moof_at` is where the
/// box starts in the file: sample positions count from there.
fn read_moof(moof: &[u8], moof_at: u64, t: &mut Track, next_dts: &mut u64) -> Result<(), String> {
    for (k, traf) in boxes(moof) {
        if &k != b"traf" {
            continue;
        }
        let tfhd = child(traf, b"tfhd").ok_or_else(|| bad("a piece has no header"))?;
        let flags = u32_at(tfhd, 0).unwrap_or(0) & 0x00FF_FFFF;
        if u32_at(tfhd, 4) != Some(t.id) {
            continue;
        }
        let mut at = 8;
        let mut base = moof_at;
        if flags & 0x1 != 0 {
            base = u64_at(tfhd, at).ok_or_else(|| bad("piece header"))?;
            at += 8;
        }
        if flags & 0x2 != 0 {
            at += 4;
        }
        let (mut dur, mut size, mut sflags) = (t.def_dur, t.def_size, t.def_flags);
        if flags & 0x8 != 0 {
            dur = u32_at(tfhd, at).ok_or_else(|| bad("piece header"))?;
            at += 4;
        }
        if flags & 0x10 != 0 {
            size = u32_at(tfhd, at).ok_or_else(|| bad("piece header"))?;
            at += 4;
        }
        if flags & 0x20 != 0 {
            sflags = u32_at(tfhd, at).ok_or_else(|| bad("piece header"))?;
        }
        // where this piece starts in time: a gap before it becomes a longer last sample
        if let Some(tfdt) = child(traf, b"tfdt") {
            let when = if tfdt.first() == Some(&1) { u64_at(tfdt, 4) } else { u32_at(tfdt, 4).map(u64::from) }.unwrap_or(0);
            match t.samples.last_mut() {
                None => {
                    t.first_dts = when;
                    *next_dts = when;
                }
                Some(last) if when > *next_dts => {
                    last.dur = last.dur.saturating_add((when - *next_dts).min(u32::MAX as u64) as u32);
                    *next_dts = when;
                }
                _ => {}
            }
        }
        let mut pos = base;
        for (k, trun) in boxes(traf) {
            if &k != b"trun" {
                continue;
            }
            let tf = u32_at(trun, 0).unwrap_or(0) & 0x00FF_FFFF;
            let count = u32_at(trun, 4).ok_or_else(|| bad("sample list"))? as usize;
            let mut at = 8;
            if tf & 0x1 != 0 {
                let off = u32_at(trun, at).ok_or_else(|| bad("sample list"))? as i32 as i64;
                pos = (base as i64 + off).max(0) as u64;
                at += 4;
            }
            let mut first_flags = None;
            if tf & 0x4 != 0 {
                first_flags = u32_at(trun, at);
                at += 4;
            }
            let per = [0x100, 0x200, 0x400, 0x800].iter().filter(|f| tf & **f != 0).count() * 4;
            if trun.len() < at + count * per {
                return Err(bad("a sample list is cut short"));
            }
            t.samples.reserve(count);
            for i in 0..count {
                let mut s = Sample { offset: pos, size, dur, cts: 0, sync: true };
                let mut f = if i == 0 { first_flags.unwrap_or(sflags) } else { sflags };
                if tf & 0x100 != 0 {
                    s.dur = u32_at(trun, at).unwrap_or(0);
                    at += 4;
                }
                if tf & 0x200 != 0 {
                    s.size = u32_at(trun, at).unwrap_or(0);
                    at += 4;
                }
                if tf & 0x400 != 0 {
                    f = u32_at(trun, at).unwrap_or(0);
                    at += 4;
                }
                if tf & 0x800 != 0 {
                    let v = u32_at(trun, at).unwrap_or(0);
                    // version 0 calls these unsigned, but muxers write signed ones in it too
                    s.cts = v as i32;
                    at += 4;
                }
                s.sync = f & 0x0001_0000 == 0;
                pos += s.size as u64;
                *next_dts += s.dur as u64;
                t.samples.push(s);
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ writing

struct Layout {
    /// (track, first sample, count) in the order the data is written
    chunks: Vec<(usize, usize, usize)>,
    total: u64,
}

fn lay_out(tracks: &[Track]) -> Layout {
    let mut pos = vec![0usize; tracks.len()];
    let mut time = vec![0u64; tracks.len()];
    let mut chunks = Vec::new();
    let mut total = 0u64;
    loop {
        // the track that is furthest behind goes next
        let Some(i) = (0..tracks.len())
            .filter(|i| pos[*i] < tracks[*i].samples.len())
            .min_by(|a, b| {
                let ta = time[*a] as f64 / tracks[*a].timescale as f64;
                let tb = time[*b] as f64 / tracks[*b].timescale as f64;
                ta.partial_cmp(&tb).unwrap_or(std::cmp::Ordering::Equal)
            })
        else {
            break;
        };
        let t = &tracks[i];
        let first = pos[i];
        let want = (INTERLEAVE * t.timescale as f64) as u64;
        let mut got = 0u64;
        while pos[i] < t.samples.len() && (got < want || pos[i] == first) {
            let s = &t.samples[pos[i]];
            got += s.dur as u64;
            total += s.size as u64;
            pos[i] += 1;
        }
        time[i] += got;
        chunks.push((i, first, pos[i] - first));
    }
    Layout { chunks, total }
}

fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(body.len() + 4);
    p.extend_from_slice(&(((version as u32) << 24) | flags).to_be_bytes());
    p.extend_from_slice(body);
    make(kind, &p)
}

fn put32(v: &mut Vec<u8>, n: u32) {
    v.extend_from_slice(&n.to_be_bytes());
}

/// The sample tables of one track: `counts` samples in each of its chunks,
/// which sit at `offsets` in the new file.
fn tables(t: &Track, counts: &[u32], offsets: &[u64]) -> Vec<u8> {
    let stsd = path(&t.trak, &[b"mdia", b"minf", b"stbl", b"stsd"]).unwrap_or(&[]);
    let mut out = make(b"stsd", stsd);

    // stts: runs of equal durations
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for s in &t.samples {
        match runs.last_mut() {
            Some((n, d)) if *d == s.dur => *n += 1,
            _ => runs.push((1, s.dur)),
        }
    }
    let mut b = Vec::new();
    put32(&mut b, runs.len() as u32);
    for (n, d) in &runs {
        put32(&mut b, *n);
        put32(&mut b, *d);
    }
    out.extend(full(b"stts", 0, 0, &b));

    // ctts: only when a picture is shown later than it is decoded
    if t.samples.iter().any(|s| s.cts != 0) {
        let mut runs: Vec<(u32, i32)> = Vec::new();
        for s in &t.samples {
            match runs.last_mut() {
                Some((n, c)) if *c == s.cts => *n += 1,
                _ => runs.push((1, s.cts)),
            }
        }
        let negative = t.samples.iter().any(|s| s.cts < 0);
        let mut b = Vec::new();
        put32(&mut b, runs.len() as u32);
        for (n, c) in &runs {
            put32(&mut b, *n);
            put32(&mut b, *c as u32);
        }
        out.extend(full(b"ctts", negative as u8, 0, &b));
    }

    // stss: the samples a player can start from, unless every one is
    if t.samples.iter().any(|s| !s.sync) {
        let keys: Vec<u32> = t.samples.iter().enumerate().filter(|(_, s)| s.sync).map(|(i, _)| i as u32 + 1).collect();
        let mut b = Vec::new();
        put32(&mut b, keys.len() as u32);
        for k in keys {
            put32(&mut b, k);
        }
        out.extend(full(b"stss", 0, 0, &b));
    }

    // stsc and co64: which samples sit in which chunk, and where each chunk is
    let mut b = Vec::new();
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for (i, n) in counts.iter().enumerate() {
        if runs.last().map(|r| r.1) != Some(*n) {
            runs.push((i as u32 + 1, *n));
        }
    }
    put32(&mut b, runs.len() as u32);
    for (first, n) in &runs {
        put32(&mut b, *first);
        put32(&mut b, *n);
        put32(&mut b, 1);
    }
    out.extend(full(b"stsc", 0, 0, &b));

    let mut b = Vec::new();
    put32(&mut b, 0);
    put32(&mut b, t.samples.len() as u32);
    for s in &t.samples {
        put32(&mut b, s.size);
    }
    out.extend(full(b"stsz", 0, 0, &b));

    let mut b = Vec::new();
    put32(&mut b, offsets.len() as u32);
    for o in offsets {
        b.extend_from_slice(&o.to_be_bytes());
    }
    out.extend(full(b"co64", 0, 0, &b));
    make(b"stbl", &out)
}

fn media_duration(t: &Track) -> u64 {
    t.samples.iter().map(|s| s.dur as u64).sum()
}

/// Where playing starts in the track's own time.
fn start_of(t: &Track) -> u64 {
    if let Some(e) = t.edit_start {
        return e.saturating_sub(t.first_dts);
    }
    // no edit list: the earliest picture is the start (the first few samples decide it)
    let mut dts = 0i64;
    let mut min = i64::MAX;
    for s in t.samples.iter().take(64) {
        min = min.min(dts + s.cts as i64);
        dts += s.dur as i64;
    }
    min.max(0) as u64
}

fn build_trak(t: &Track, new_id: u32, counts: &[u32], offsets: &[u64]) -> (Vec<u8>, u64) {
    let media = media_duration(t);
    let start = start_of(t).min(media);
    let shown = (media - start) * MOVIE_TIMESCALE / t.timescale as u64;
    let mut out = Vec::new();
    for (kind, payload) in boxes(&t.trak) {
        match &kind {
            b"tkhd" => {
                let mut p = payload.to_vec();
                if p.len() >= 4 {
                    p[3] |= 0x3; // enabled, in the movie
                }
                if p.first() == Some(&1) && p.len() >= 36 {
                    p[20..24].copy_from_slice(&new_id.to_be_bytes());
                    p[28..36].copy_from_slice(&shown.to_be_bytes());
                } else if p.len() >= 24 {
                    p[12..16].copy_from_slice(&new_id.to_be_bytes());
                    p[20..24].copy_from_slice(&(shown.min(u32::MAX as u64) as u32).to_be_bytes());
                }
                out.extend(make(b"tkhd", &p));
                if start > 0 {
                    let mut e = Vec::new();
                    put32(&mut e, 1);
                    if shown > u32::MAX as u64 || start > i32::MAX as u64 {
                        e.extend_from_slice(&shown.to_be_bytes());
                        e.extend_from_slice(&start.to_be_bytes());
                        put32(&mut e, 0x0001_0000);
                        out.extend(make(b"edts", &full(b"elst", 1, 0, &e)));
                    } else {
                        put32(&mut e, shown as u32);
                        put32(&mut e, start as u32);
                        put32(&mut e, 0x0001_0000);
                        out.extend(make(b"edts", &full(b"elst", 0, 0, &e)));
                    }
                }
            }
            b"mdia" => {
                let mut mdia = Vec::new();
                for (kind, payload) in boxes(payload) {
                    match &kind {
                        b"mdhd" => {
                            let mut p = payload.to_vec();
                            if p.first() == Some(&1) && p.len() >= 32 {
                                p[24..32].copy_from_slice(&media.to_be_bytes());
                            } else if p.len() >= 20 {
                                p[16..20].copy_from_slice(&(media.min(u32::MAX as u64) as u32).to_be_bytes());
                            }
                            mdia.extend(make(b"mdhd", &p));
                        }
                        b"minf" => {
                            let mut minf = Vec::new();
                            for (kind, payload) in boxes(payload) {
                                if &kind == b"stbl" {
                                    minf.extend(tables(t, counts, offsets));
                                } else {
                                    minf.extend(make(&kind, payload));
                                }
                            }
                            mdia.extend(make(b"minf", &minf));
                        }
                        _ => mdia.extend(make(&kind, payload)),
                    }
                }
                out.extend(make(b"mdia", &mdia));
            }
            _ => {} // edit lists are written anew; the rest only made sense for the pieces
        }
    }
    (make(b"trak", &out), shown)
}

fn build_head(tracks: &[Track], layout: &Layout, data_at: u64) -> Vec<u8> {
    // where each chunk lands
    let mut offsets: Vec<Vec<u64>> = vec![Vec::new(); tracks.len()];
    let mut counts: Vec<Vec<u32>> = vec![Vec::new(); tracks.len()];
    let mut at = data_at;
    for &(k, first, n) in &layout.chunks {
        offsets[k].push(at);
        counts[k].push(n as u32);
        at += tracks[k].samples[first..first + n].iter().map(|s| s.size as u64).sum::<u64>();
    }
    let mut traks = Vec::new();
    let mut longest = 0u64;
    for (k, t) in tracks.iter().enumerate() {
        let (trak, shown) = build_trak(t, k as u32 + 1, &counts[k], &offsets[k]);
        longest = longest.max(shown);
        traks.extend(trak);
    }
    let mut m = Vec::new();
    put32(&mut m, 0); // created
    put32(&mut m, 0); // changed
    put32(&mut m, MOVIE_TIMESCALE as u32);
    put32(&mut m, longest.min(u32::MAX as u64) as u32);
    put32(&mut m, 0x0001_0000); // speed 1
    m.extend_from_slice(&[0x01, 0x00, 0, 0]); // volume 1, reserved
    m.extend_from_slice(&[0; 8]);
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        put32(&mut m, v);
    }
    m.extend_from_slice(&[0; 24]);
    put32(&mut m, tracks.len() as u32 + 1);
    let mut moov = full(b"mvhd", 0, 0, &m);
    moov.extend(traks);

    let only_sound = tracks.iter().all(|t| t.sound);
    let mut f = Vec::new();
    if only_sound {
        f.extend_from_slice(b"M4A ");
        put32(&mut f, 0);
        f.extend_from_slice(b"M4A mp42isom");
    } else {
        f.extend_from_slice(b"isom");
        put32(&mut f, 0x200);
        f.extend_from_slice(b"isomiso2mp41");
    }
    let mut head = make(b"ftyp", &f);
    head.extend(make(b"moov", &moov));
    head
}

/// Join the tracks into one MP4 written to `out`. Returns the bytes written.
pub fn mux<R: Read + Seek, W: Write>(inputs: &mut [R], out: &mut W) -> Result<u64, String> {
    let mut tracks = Vec::new();
    for r in inputs.iter_mut() {
        tracks.push(read_track(r)?);
    }
    let layout = lay_out(&tracks);
    // the index does not change size with the positions in it: build it once to measure it
    let head_len = build_head(&tracks, &layout, 0).len() as u64;
    let head = build_head(&tracks, &layout, head_len + 16);
    let w = |e: io::Error| format!("Not enough disk space or cannot write the file: {e}");
    out.write_all(&head).map_err(w)?;
    out.write_all(&1u32.to_be_bytes()).map_err(w)?;
    out.write_all(b"mdat").map_err(w)?;
    out.write_all(&(layout.total + 16).to_be_bytes()).map_err(w)?;

    let mut buf = vec![0u8; 1 << 20];
    for &(k, first, n) in &layout.chunks {
        let samples = &tracks[k].samples[first..first + n];
        let mut i = 0;
        while i < samples.len() {
            // samples that follow each other in the source are read in one go
            let start = samples[i].offset;
            let mut len = samples[i].size as u64;
            let mut j = i + 1;
            while j < samples.len() && samples[j].offset == start + len {
                len += samples[j].size as u64;
                j += 1;
            }
            let r = &mut inputs[k];
            r.seek(SeekFrom::Start(start)).map_err(|e| format!("Cannot read the downloaded track: {e}"))?;
            let mut left = len;
            while left > 0 {
                let take = left.min(buf.len() as u64) as usize;
                r.read_exact(&mut buf[..take]).map_err(|_| bad("the file is cut short"))?;
                out.write_all(&buf[..take]).map_err(w)?;
                left -= take as u64;
            }
            i = j;
        }
    }
    out.flush().map_err(w)?;
    Ok(head.len() as u64 + 16 + layout.total)
}

// --------------------------------------------------------- parts as one file

/// Several files read as if they were one, in order: the downloaded parts of
/// a track, without copying them into one file first.
pub struct PartsReader {
    /// (path, where it starts in the whole, its length)
    files: Vec<(PathBuf, u64, u64)>,
    total: u64,
    pos: u64,
    open: Option<(usize, File)>,
}

impl PartsReader {
    pub fn new(paths: Vec<PathBuf>) -> io::Result<Self> {
        let mut files = Vec::with_capacity(paths.len());
        let mut total = 0u64;
        for p in paths {
            let len = std::fs::metadata(&p)?.len();
            files.push((p, total, len));
            total += len;
        }
        Ok(Self { files, total, pos: 0, open: None })
    }
}

impl Read for PartsReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.total || buf.is_empty() {
            return Ok(0);
        }
        let i = self.files.partition_point(|(_, start, len)| start + len <= self.pos);
        let (path, start, len) = &self.files[i];
        if self.open.as_ref().map(|(k, _)| *k) != Some(i) {
            self.open = Some((i, File::open(path)?));
        }
        let f = &mut self.open.as_mut().unwrap().1;
        let inside = self.pos - start;
        f.seek(SeekFrom::Start(inside))?;
        let take = buf.len().min((len - inside) as usize);
        let n = f.read(&mut buf[..take])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "a part is shorter than it was"));
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for PartsReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.total as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if p < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"));
        }
        self.pos = p as u64;
        Ok(self.pos)
    }
}

/// For tests: a small fragmented MP4 the way video sites serve a track,
/// `frags` pieces of `per` samples each. Sample `n` is `size` bytes of the
/// value `tag + n`.
#[doc(hidden)]
pub fn sample_track(tag: u8, sound: bool, timescale: u32, frags: usize, per: usize, size: usize, dur: u32) -> Vec<u8> {
    let mut tkhd = vec![0u8; 84];
    tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&timescale.to_be_bytes());
    let mut hdlr = vec![0u8; 25];
    hdlr[8..12].copy_from_slice(if sound { b"soun" } else { b"vide" });
    let stsd = [0u8, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 16, b'm', b'p', b'4', b'a', 0, 0, 0, 0, 0, 0, 0, 1];
    let stbl = [make(b"stsd", &stsd), full(b"stts", 0, 0, &[0; 4])].concat();
    let minf = [make(if sound { b"smhd" } else { b"vmhd" }, &[0; 8]), make(b"stbl", &stbl)].concat();
    let mdia = [make(b"mdhd", &mdhd), make(b"hdlr", &hdlr), make(b"minf", &minf)].concat();
    let trak = [make(b"tkhd", &tkhd), make(b"mdia", &mdia)].concat();
    let mut trex = vec![0u8; 24];
    trex[4..8].copy_from_slice(&1u32.to_be_bytes());
    trex[12..16].copy_from_slice(&dur.to_be_bytes());
    let moov = [full(b"mvhd", 0, 0, &[0; 96]), make(b"trak", &trak), make(b"mvex", &make(b"trex", &trex))].concat();
    let mut file = [make(b"ftyp", b"dashiso6"), make(b"moov", &moov), make(b"sidx", &[0; 20])].concat();
    let mut n = 0usize;
    for f in 0..frags {
        let mut tfhd = Vec::new();
        put32(&mut tfhd, 1);
        let mut tfdt = Vec::new();
        put32(&mut tfdt, (f * per) as u32 * dur);
        // sizes and flags per sample; the first of a piece is a key frame
        let mut trun = Vec::new();
        put32(&mut trun, per as u32);
        put32(&mut trun, 0); // data offset, filled below
        for i in 0..per {
            put32(&mut trun, size as u32);
            put32(&mut trun, if i == 0 || sound { 0 } else { 0x0001_0000 });
        }
        let traf = [full(b"tfhd", 0, 0x020000, &tfhd), full(b"tfdt", 0, 0, &tfdt), full(b"trun", 0, 0x601, &trun)].concat();
        let mut moof = make(b"moof", &[full(b"mfhd", 0, 0, &[0; 4]), make(b"traf", &traf)].concat());
        let data_offset = moof.len() as u32 + 8;
        let at = moof.len() - trun.len() + 4;
        moof[at..at + 4].copy_from_slice(&data_offset.to_be_bytes());
        file.extend(moof);
        let mut data = Vec::new();
        for _ in 0..per {
            data.extend(std::iter::repeat(tag.wrapping_add(n as u8)).take(size));
            n += 1;
        }
        file.extend(make(b"mdat", &data));
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn table<'a>(trak: &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
        path(trak, &[b"mdia", b"minf", b"stbl", kind]).unwrap()
    }

    #[test]
    fn two_tracks_become_one_plain_mp4() {
        let video = sample_track(0, false, 1000, 4, 5, 100, 200); // 4 s, 20 samples
        let audio = sample_track(100, true, 1000, 2, 20, 10, 100); // 4 s, 40 samples
        let mut out = Vec::new();
        let n = mux(&mut [Cursor::new(video), Cursor::new(audio)], &mut out).unwrap();
        assert_eq!(n as usize, out.len());

        let top = boxes(&out);
        assert_eq!(top.iter().map(|(k, _)| k).collect::<Vec<_>>(), vec![b"ftyp", b"moov", b"mdat"], "the index comes before the data");
        let moov = top[1].1;
        assert!(child(moov, b"mvex").is_none(), "no longer in pieces");
        let traks: Vec<&[u8]> = boxes(moov).into_iter().filter(|(k, _)| k == b"trak").map(|(_, p)| p).collect();
        assert_eq!(traks.len(), 2);
        assert_eq!(u32_at(child(moov, b"mvhd").unwrap(), 16), Some(4000), "four seconds");
        for (k, (trak, (tag, count, size))) in traks.iter().zip([(0u8, 20usize, 100usize), (100, 40, 10)]).enumerate() {
            assert_eq!(u32_at(child(trak, b"tkhd").unwrap(), 12), Some(k as u32 + 1));
            assert_eq!(u32_at(child(trak, b"tkhd").unwrap(), 20), Some(4000));
            let stsz = table(trak, b"stsz");
            assert_eq!(u32_at(stsz, 8), Some(count as u32));
            // walk the chunks: every sample's bytes are where the tables say
            let (stsc, co64) = (table(trak, b"stsc"), table(trak, b"co64"));
            let chunks = u32_at(co64, 4).unwrap() as usize;
            assert!(chunks >= 4, "interleaved a second at a time, got {chunks} chunks");
            let runs: Vec<(u32, u32)> = (0..u32_at(stsc, 4).unwrap() as usize).map(|i| (u32_at(stsc, 8 + i * 12).unwrap(), u32_at(stsc, 12 + i * 12).unwrap())).collect();
            let mut sample = 0usize;
            for c in 0..chunks {
                let per = runs.iter().rev().find(|(first, _)| *first as usize <= c + 1).unwrap().1 as usize;
                let mut at = u64_at(co64, 8 + c * 8).unwrap() as usize;
                for _ in 0..per {
                    assert!(out[at..at + size].iter().all(|b| *b == tag.wrapping_add(sample as u8)), "track {k} sample {sample}");
                    at += size;
                    sample += 1;
                }
            }
            assert_eq!(sample, count);
        }
        // key frames: the first sample of each piece of the picture, every sample of the sound
        let stss = table(traks[0], b"stss");
        assert_eq!((0..4).map(|i| u32_at(stss, 8 + i * 4).unwrap()).collect::<Vec<_>>(), vec![1, 6, 11, 16]);
        assert!(path(traks[1], &[b"mdia", b"minf", b"stbl", b"stss"]).is_none());
    }

    #[test]
    fn one_sound_track_becomes_an_m4a() {
        let audio = sample_track(7, true, 44100, 3, 4, 20, 1024);
        let mut out = Vec::new();
        mux(&mut [Cursor::new(audio)], &mut out).unwrap();
        assert_eq!(&out[8..12], b"M4A ");
        let moov = boxes(&out)[1].1;
        let trak = child(moov, b"trak").unwrap();
        assert_eq!(u32_at(table(trak, b"stsz"), 8), Some(12));
        assert_eq!(u32_at(path(trak, &[b"mdia", b"mdhd"]).unwrap(), 16), Some(12 * 1024));
    }

    #[test]
    fn what_is_not_a_fragmented_mp4_says_so() {
        let mut out = Vec::new();
        let e = mux(&mut [Cursor::new(vec![0x1A, 0x45, 0xDF, 0xA3, 0, 0, 0, 0, 0, 0, 0, 0])], &mut out).unwrap_err();
        assert!(e.contains("WebM"), "{e}");
        let e = mux(&mut [Cursor::new(b"<html>not a video</html>".to_vec())], &mut out).unwrap_err();
        assert!(e.contains("could not be read"), "{e}");
    }

    #[test]
    fn parts_read_as_one_file() {
        let dir = std::env::temp_dir().join(format!("downlite-parts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths: Vec<PathBuf> = (0..3).map(|i| dir.join(format!("{i}"))).collect();
        std::fs::write(&paths[0], b"abc").unwrap();
        std::fs::write(&paths[1], b"defgh").unwrap();
        std::fs::write(&paths[2], b"ij").unwrap();
        let mut r = PartsReader::new(paths).unwrap();
        let mut all = String::new();
        r.read_to_string(&mut all).unwrap();
        assert_eq!(all, "abcdefghij");
        r.seek(SeekFrom::Start(2)).unwrap();
        let mut four = [0u8; 4];
        r.read_exact(&mut four).unwrap();
        assert_eq!(&four, b"cdef");
        assert_eq!(r.seek(SeekFrom::End(-1)).unwrap(), 9);
        let _ = std::fs::remove_dir_all(dir);
    }
}
