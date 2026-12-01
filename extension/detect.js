// DownLite video detection: the parts that need no browser API, so the service
// worker, the popup and the Node tests can all load them.
//
// What counts as "media on the page":
//   - an HLS playlist (.m3u8, or a mpegurl content type) or a DASH manifest
//     (.mpd, or dash+xml). The video parts (.ts, .m4s ...) are never listed:
//     the playlist stands for all of them.
//   - a plain media file (video/* or audio/*, or a known extension) that is
//     at least MIN_MEDIA bytes, so sound effects and tracking clips stay out.
//     A request for the middle of a file (a player seeking) is not a new file.
(function (root) {
  const MIN_MEDIA = 200 * 1024;
  const MAX_ITEMS = 40;

  const SKIP_TYPES = new Set(["image", "stylesheet", "script", "font", "ping", "csp_report", "websocket", "beacon"]);
  const SEGMENT_EXT = new Set(["ts", "m4s", "m4f", "cmfv", "cmfa", "vtt", "webvtt", "mts"]);
  const HLS_MIME = /mpegurl/i;
  const DASH_MIME = /dash\+xml/i;
  const MEDIA_EXT = {
    mp4: "video/mp4", m4v: "video/mp4", webm: "video/webm", mkv: "video/x-matroska", mov: "video/quicktime",
    ogv: "video/ogg", avi: "video/x-msvideo", flv: "video/x-flv",
    mp3: "audio/mpeg", m4a: "audio/mp4", ogg: "audio/ogg", oga: "audio/ogg", opus: "audio/ogg", flac: "audio/flac", wav: "audio/wav", aac: "audio/aac",
  };
  const MIME_EXT = {
    "video/mp4": "mp4", "video/webm": "webm", "video/x-matroska": "mkv", "video/quicktime": "mov", "video/ogg": "ogv",
    "audio/mpeg": "mp3", "audio/mp4": "m4a", "audio/ogg": "ogg", "audio/flac": "flac", "audio/wav": "wav", "audio/x-wav": "wav", "audio/aac": "aac", "audio/webm": "webm",
  };
  // video/audio types that are pieces of a stream, not files
  const SEGMENT_MIME = /^(video|audio)\/(mp2t|iso\.segment|vnd\.dlna\.mpeg-tts)/i;

  function parseUrl(url) {
    try { return new URL(url); } catch { return null; }
  }
  function extOf(url) {
    const u = parseUrl(url);
    if (!u) return "";
    const last = u.pathname.split("/").pop() || "";
    const dot = last.lastIndexOf(".");
    return dot < 0 ? "" : last.slice(dot + 1).toLowerCase();
  }
  /** Same file, whatever the query (tokens, ranges) says. */
  function keyOf(url) {
    const u = parseUrl(url);
    return u ? u.origin + u.pathname : String(url);
  }

  /**
   * Is this response media? `d` = { url, type, status, contentType, contentLength, contentRange }.
   * Returns { kind: "hls" | "dash" | "media", ext, mime, size } or null.
   */
  /**
   * Sites that feed their player in pieces no single address holds (YouTube's
   * googlevideo parts are one track and a slice each): only the page address
   * is worth handing over, and DownLite passes it to yt-dlp.
   */
  const PAGE_ONLY = /(^|\.)(youtube\.com|youtube-nocookie\.com|youtu\.be|googlevideo\.com)$/i;
  function needsPage(url) {
    const u = parseUrl(url);
    return !!u && PAGE_ONLY.test(u.hostname);
  }

  function classify(d) {
    if (!d || !/^https?:/i.test(d.url || "")) return null;
    if (needsPage(d.url)) return null;
    if (d.type && SKIP_TYPES.has(d.type)) return null;
    if (d.status && d.status !== 200 && d.status !== 206) return null;
    const ct = String(d.contentType || "").split(";")[0].trim().toLowerCase();
    const ext = extOf(d.url);
    if (ext === "m3u8" || HLS_MIME.test(ct)) {
      return { kind: "hls", ext: "m3u8", mime: ct || "application/vnd.apple.mpegurl", size: null };
    }
    if (DASH_MIME.test(ct) || ext === "mpd") {
      return { kind: "dash", ext: "mpd", mime: ct || "application/dash+xml", size: null };
    }
    if (SEGMENT_EXT.has(ext) || SEGMENT_MIME.test(ct)) return null;
    const isMediaType = /^(video|audio)\//.test(ct);
    const knownExt = Object.prototype.hasOwnProperty.call(MEDIA_EXT, ext);
    if (!isMediaType && !(knownExt && (!ct || ct === "application/octet-stream" || ct === "binary/octet-stream"))) return null;

    let size = Number(d.contentLength);
    size = Number.isFinite(size) && size > 0 ? size : null;
    if (d.status === 206 || d.contentRange) {
      const m = /bytes\s+(\d+)-(\d+)\/(\d+|\*)/i.exec(String(d.contentRange || ""));
      if (!m) return null;
      if (Number(m[1]) !== 0) return null;      // a piece from the middle: the player is seeking
      size = m[3] === "*" ? null : Number(m[3]); // the whole file, not this piece
    }
    if (size !== null && size < MIN_MEDIA) return null;
    // a short audio-only .aac piece of an HLS stream is not a file either
    if (ext === "aac" && (size === null || size < 1024 * 1024)) return null;
    const mime = isMediaType ? ct : MEDIA_EXT[ext];
    return { kind: "media", ext: MIME_EXT[mime] || (knownExt ? ext : "mp4"), mime, size };
  }

  // ---------------------------------------------------------- playlists

  function attrs(s) {
    const out = {};
    const re = /([A-Z0-9-]+)=("([^"]*)"|[^,]*)/g;
    let m;
    while ((m = re.exec(s))) out[m[1]] = m[3] !== undefined ? m[3] : m[2];
    return out;
  }
  function resolve(base, ref) {
    try { return new URL(ref, base).toString(); } catch { return null; }
  }
  function isoSeconds(s) {
    const m = /^P(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:([\d.]+)S)?)?$/.exec(String(s || "").trim());
    return m ? (+m[1] || 0) * 86400 + (+m[2] || 0) * 3600 + (+m[3] || 0) * 60 + (+m[4] || 0) : 0;
  }

  /**
   * What the playlist text says: { master, children, live, protected, height, duration }.
   * `children` are the addresses of the playlists a master points to (they are
   * not listed on their own), `live` means no end yet, `protected` means a
   * key scheme DownLite does not touch.
   */
  function inspect(text, kind, base) {
    text = String(text || "");
    const info = { master: false, children: [], live: false, protected: false, height: 0, duration: 0 };
    if (kind === "dash") {
      const tag = /<MPD\b[^>]*>/i.exec(text);
      info.live = !!tag && /\btype\s*=\s*["']dynamic["']/i.test(tag[0]);
      info.protected = /<ContentProtection\b/i.test(text);
      for (const m of text.matchAll(/\bheight\s*=\s*["'](\d+)["']/gi)) info.height = Math.max(info.height, +m[1]);
      info.duration = isoSeconds((/mediaPresentationDuration\s*=\s*["']([^"']+)["']/i.exec(text) || [])[1]);
      return info;
    }
    if (!/^\s*#EXTM3U/.test(text)) return info;
    const lines = text.split(/\r?\n/).map((l) => l.trim());
    info.master = lines.some((l) => l.startsWith("#EXT-X-STREAM-INF"));
    for (let i = 0; i < lines.length; i++) {
      const l = lines[i];
      if (l.startsWith("#EXT-X-STREAM-INF:")) {
        const a = attrs(l.slice(18));
        const r = /x(\d+)/i.exec(a.RESOLUTION || "");
        if (r) info.height = Math.max(info.height, +r[1]);
        const next = lines.slice(i + 1).find((x) => x && !x.startsWith("#"));
        const u = next && resolve(base, next);
        if (u) info.children.push(u);
      } else if (l.startsWith("#EXT-X-MEDIA:")) {
        const a = attrs(l.slice(13));
        const u = a.URI && resolve(base, a.URI);
        if (u) info.children.push(u);
      } else if (l.startsWith("#EXT-X-KEY:")) {
        const a = attrs(l.slice(11));
        const method = (a.METHOD || "NONE").toUpperCase();
        const fmt = a.KEYFORMAT;
        if (method !== "NONE" && (method !== "AES-128" || (fmt && fmt.toLowerCase() !== "identity"))) info.protected = true;
      } else if (l.startsWith("#EXTINF:")) {
        info.duration += parseFloat(l.slice(8)) || 0;
      }
    }
    info.live = !info.master && !lines.includes("#EXT-X-ENDLIST") && lines.some((l) => l.startsWith("#EXTINF"));
    return info;
  }

  // -------------------------------------------------------------- the list

  /** Add or refresh an item. Newest first, same file once, at most MAX_ITEMS. */
  function addItem(list, item) {
    const key = keyOf(item.url);
    const old = list.find((x) => x.key === key);
    const merged = { ...(old || {}), ...item, key };
    if (old && old.size && !item.size) merged.size = old.size;
    if (old && old.id) merged.id = old.id;
    const rest = list.filter((x) => x.key !== key);
    return [merged, ...rest].slice(0, MAX_ITEMS);
  }

  /** What the person sees: playlists that only belong to a master are left out. */
  function visible(list) {
    const hidden = new Set();
    for (const x of list) if (x.master) for (const c of x.children || []) hidden.add(keyOf(c));
    return list.filter((x) => !hidden.has(x.key));
  }

  function humanSize(n) {
    if (!n) return "";
    const u = ["B", "KB", "MB", "GB"];
    let i = 0;
    while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
    return `${n >= 100 || i === 0 ? Math.round(n) : n.toFixed(1)} ${u[i]}`;
  }
  function humanDuration(s) {
    s = Math.round(s || 0);
    if (!s) return "";
    const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
    return h ? `${h}:${String(m).padStart(2, "0")}:${String(sec).padStart(2, "0")}` : `${m}:${String(sec).padStart(2, "0")}`;
  }
  function qualityFromUrl(url) {
    const m = /(?:^|[^0-9])(2160|1440|1080|720|576|480|360|240|144)p?(?:[^0-9]|$)/.exec(String(url).replace(/^https?:\/\/[^/]+/, ""));
    return m ? +m[1] : 0;
  }

  /** The words under an item's title: type, quality, length, size. */
  function describe(x) {
    const type = x.kind === "hls" ? "HLS stream" : x.kind === "dash" ? "DASH stream" : `${(x.ext || "video").toUpperCase()} ${/^audio/.test(x.mime || "") ? "audio" : "video"}`;
    const h = x.height || qualityFromUrl(x.url);
    const parts = [type];
    if (h) parts.push(x.kind === "hls" || x.kind === "dash" ? (x.master || x.kind === "dash" ? `up to ${h}p` : `${h}p`) : `${h}p`);
    if (x.duration) parts.push(humanDuration(x.duration));
    if (x.size) parts.push(humanSize(x.size));
    return parts.join(" · ");
  }
  /** Why an item cannot be saved, or "" when it can. */
  function blocked(x) {
    if (x.live) return "Live stream: DownLite saves finished videos only";
    if (x.protected) return "Protected (DRM): DownLite does not save protected videos";
    return "";
  }

  /** A file name for a plain media file whose address says nothing useful. */
  function fileNameFor(x, title) {
    const u = parseUrl(x.url);
    const last = u ? decodeURIComponent((u.pathname.split("/").pop() || "").replace(/\+/g, " ")) : "";
    const t = String(title || "").replace(/[<>:"/\\|?*\u0000-\u001f]/g, "_").replace(/\s+/g, " ").trim().slice(0, 120);
    if (last && /\.[a-z0-9]{2,4}$/i.test(last) && !/^(videoplayback|download|media|stream|file)\b/i.test(last)) return last;
    return t ? `${t}.${x.ext || "mp4"}` : last || undefined;
  }

  const api = { needsPage, MIN_MEDIA, MAX_ITEMS, SKIP_TYPES, classify, inspect, addItem, visible, keyOf, humanSize, humanDuration, qualityFromUrl, describe, blocked, fileNameFor, isoSeconds };
  root.DownLiteDetect = api;
  if (typeof module !== "undefined" && module.exports) module.exports = api;
})(typeof self !== "undefined" ? self : globalThis);
