// Tests of the browser extension's video detection. Run: node --test tests/
// The pure helpers are loaded as they are; background.js runs in a sandbox with
// a fake `chrome`, so the wiring (what is listed, the badge, the hand-off to
// the app) is checked without a browser.
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ext = (f) => path.join(__dirname, "..", "extension", f);
const D = require(ext("detect.js"));

const resp = (o) => ({ type: "xmlhttprequest", status: 200, ...o });

test("playlists and manifests are found by address and by content type", () => {
  assert.equal(D.classify(resp({ url: "https://c.example/v/master.m3u8?sig=1" })).kind, "hls");
  assert.equal(D.classify(resp({ url: "https://c.example/play", contentType: "application/vnd.apple.mpegurl; charset=utf-8" })).kind, "hls");
  assert.equal(D.classify(resp({ url: "https://c.example/play", contentType: "application/x-mpegURL" })).kind, "hls");
  assert.equal(D.classify(resp({ url: "https://c.example/a/manifest.mpd" })).kind, "dash");
  assert.equal(D.classify(resp({ url: "https://c.example/manifest", contentType: "application/dash+xml" })).kind, "dash");
});

test("the parts of a stream are never listed", () => {
  for (const u of ["https://c.example/seg1.ts", "https://c.example/s/00001.m4s", "https://c.example/x.cmfv", "https://c.example/c.vtt"]) {
    assert.equal(D.classify(resp({ url: u, contentType: "video/mp4", contentLength: "900000" })), null, u);
  }
  assert.equal(D.classify(resp({ url: "https://c.example/seg", contentType: "video/mp2t", contentLength: "900000" })), null);
  assert.equal(D.classify(resp({ url: "https://c.example/a.aac", contentType: "audio/aac", contentLength: "90000" })), null);
});

test("plain media files: by type or extension, big enough, whole file only", () => {
  const big = { contentLength: String(5 * 1024 * 1024) };
  const mp4 = D.classify(resp({ url: "https://c.example/clip.mp4", contentType: "video/mp4", ...big }));
  assert.deepEqual([mp4.kind, mp4.ext, mp4.size], ["media", "mp4", 5 * 1024 * 1024]);
  assert.equal(D.classify(resp({ url: "https://c.example/song", contentType: "audio/mpeg", ...big })).ext, "mp3");
  assert.equal(D.classify(resp({ url: "https://c.example/movie.mkv", contentType: "application/octet-stream", ...big })).kind, "media");
  // too small: a sound effect, a tracking clip
  assert.equal(D.classify(resp({ url: "https://c.example/ding.mp3", contentType: "audio/mpeg", contentLength: "30000" })), null);
  // not media at all
  assert.equal(D.classify(resp({ url: "https://c.example/page.html", contentType: "text/html", ...big })), null);
  assert.equal(D.classify(resp({ url: "https://c.example/a.png", type: "image", contentType: "image/png", ...big })), null);
  assert.equal(D.classify(resp({ url: "https://c.example/clip.mp4", contentType: "video/mp4", status: 404 })), null);
  assert.equal(D.classify(resp({ url: "blob:https://c.example/x", contentType: "video/mp4" })), null);
});

test("a player seeking is not a new file, and a range answer carries the full size", () => {
  const mid = D.classify(resp({ url: "https://c.example/v.mp4", contentType: "video/mp4", status: 206, contentLength: "1000000", contentRange: "bytes 4000000-4999999/9000000" }));
  assert.equal(mid, null);
  const start = D.classify(resp({ url: "https://c.example/v.mp4", contentType: "video/mp4", status: 206, contentLength: "1000000", contentRange: "bytes 0-999999/9000000" }));
  assert.equal(start.size, 9000000);
  assert.equal(D.classify(resp({ url: "https://c.example/v.mp4", contentType: "video/mp4", status: 206, contentLength: "10" })), null, "a 206 without a range is not trusted");
});

const MASTER = `#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="en",URI="audio/en.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,AUDIO="a"
v360/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080,AUDIO="a"
https://other.example/v1080.m3u8
`;
const VOD = `#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI="k"\n#EXTINF:4.0,\na.ts\n#EXTINF:3.5,\nb.ts\n#EXT-X-ENDLIST\n`;

test("a master playlist: children are collected, the best quality is known", () => {
  const i = D.inspect(MASTER, "hls", "https://c.example/v/master.m3u8");
  assert.equal(i.master, true);
  assert.equal(i.height, 1080);
  assert.deepEqual(i.children, ["https://c.example/v/audio/en.m3u8", "https://c.example/v/v360/index.m3u8", "https://other.example/v1080.m3u8"]);
  assert.equal(i.live, false);
});

test("a finished media playlist, a live one and a protected one", () => {
  const vod = D.inspect(VOD, "hls", "https://c.example/p.m3u8");
  assert.deepEqual([vod.master, vod.live, vod.protected, vod.duration], [false, false, false, 7.5]);
  const live = D.inspect("#EXTM3U\n#EXTINF:4,\na.ts\n#EXTINF:4,\nb.ts\n", "hls", "https://c.example/p.m3u8");
  assert.equal(live.live, true);
  assert.match(D.blocked({ live: true }), /Live stream/);
  const drm = D.inspect('#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://x",KEYFORMAT="com.apple.streamingkeydelivery"\n#EXTINF:4,\na.ts\n#EXT-X-ENDLIST\n', "hls", "https://c.example/p.m3u8");
  assert.equal(drm.protected, true);
  assert.match(D.blocked({ protected: true }), /DRM/);
  assert.equal(D.blocked(vod), "");
  assert.equal(D.inspect("<html>", "hls", "https://x/").master, false, "not a playlist: nothing claimed");
});

test("DASH manifests: live, protected, quality, length", () => {
  const mpd = '<MPD type="static" mediaPresentationDuration="PT1H2M3S"><Period><AdaptationSet><Representation height="720"/><Representation height="1080"/></AdaptationSet></Period></MPD>';
  const i = D.inspect(mpd, "dash", "https://x/m.mpd");
  assert.deepEqual([i.live, i.protected, i.height, i.duration], [false, false, 1080, 3723]);
  assert.equal(D.inspect('<MPD type="dynamic"></MPD>', "dash", "https://x/m.mpd").live, true);
  assert.equal(D.inspect("<MPD><Period><AdaptationSet><ContentProtection schemeIdUri='urn:uuid:1'/></AdaptationSet></Period></MPD>", "dash", "https://x/m.mpd").protected, true);
});

test("the list: same file once, newest first, variants of a master hidden", () => {
  let list = [];
  list = D.addItem(list, { id: "1", url: "https://c.example/v/v360/index.m3u8?t=1", kind: "hls" });
  list = D.addItem(list, { id: "2", url: "https://c.example/v/master.m3u8", kind: "hls", master: true, children: ["https://c.example/v/v360/index.m3u8"] });
  list = D.addItem(list, { id: "3", url: "https://c.example/v/v360/index.m3u8?t=2", kind: "hls" });
  assert.equal(list.length, 2, "the same playlist with another token is one item");
  assert.equal(list[0].id, "1", "the first id is kept when an item is seen again");
  assert.deepEqual(D.visible(list).map((x) => x.id), ["2"]);
  let many = [];
  for (let i = 0; i < 60; i++) many = D.addItem(many, { id: String(i), url: `https://c.example/m${i}.mp4`, kind: "media" });
  assert.equal(many.length, D.MAX_ITEMS);
  assert.equal(many[0].id, "59");
});

test("what the list says about an item", () => {
  assert.equal(D.describe({ kind: "hls", url: "https://x/a.m3u8", master: true, height: 1080, duration: 3723 }), "HLS stream · up to 1080p · 1:02:03");
  assert.equal(D.describe({ kind: "media", ext: "mp4", mime: "video/mp4", url: "https://x/clip_720p.mp4", size: 23.4 * 1024 * 1024 }), "MP4 video · 720p · 23.4 MB");
  assert.equal(D.describe({ kind: "media", ext: "mp3", mime: "audio/mpeg", url: "https://x/s.mp3", size: 4 * 1024 * 1024 }), "MP3 audio · 4.0 MB");
  assert.equal(D.humanSize(512), "512 B");
  assert.equal(D.humanDuration(59), "0:59");
});

test("file names for plain media come from the page title when the address says nothing", () => {
  assert.equal(D.fileNameFor({ url: "https://x/dl/Holiday%202020.mp4", ext: "mp4" }, "Some page"), "Holiday 2020.mp4");
  assert.equal(D.fileNameFor({ url: "https://x/videoplayback?id=1", ext: "mp4" }, 'My: "video" / 1'), "My_ _video_ _ 1.mp4");
});

// ---------------------------------------------------------------- background.js

function sandbox() {
  const store = {};
  const badges = {};
  const listeners = {};
  const posts = [];
  const asked = [];   // what was sent to /video/options
  const picks = [];   // what was sent to /video/add
  const injected = []; // tabs the button was put into
  const app = { options: null };
  const ev = (name) => ({ addListener: (fn, ...rest) => { (listeners[name] ||= []).push({ fn, rest }); } });
  const chrome = {
    storage: {
      local: { get: async (d) => ({ ...d }), set: async () => {} },
      session: {
        get: async (k) => (k in store ? { [k]: JSON.parse(JSON.stringify(store[k])) } : {}),
        set: async (o) => Object.assign(store, JSON.parse(JSON.stringify(o))),
        remove: async (k) => { delete store[k]; },
      },
    },
    action: {
      setBadgeText: async ({ tabId, text }) => { (badges[tabId] ||= {}).text = text; },
      setBadgeBackgroundColor: async ({ tabId, color }) => { (badges[tabId] ||= {}).color = color; },
      setBadgeTextColor: async () => {},
    },
    cookies: { getAll: async () => [{ name: "sid", value: "abc" }] },
    scripting: { executeScript: async (o) => { injected.push(o); } },
    tabs: { query: (_q, cb) => cb([{ id: 1, url: "https://a.example/" }, { id: 2, url: "https://b.example/", discarded: true }]), onUpdated: ev("tabs.updated"), onRemoved: ev("tabs.removed"), get: async () => ({ id: 7, title: "Great video page", url: "https://site.example/watch?v=1" }) },
    runtime: { onStartup: ev("startup"), onInstalled: ev("installed"), onMessage: ev("message"), getManifest: () => ({ version: "1.3.0" }), reload() {} },
    contextMenus: { onClicked: ev("menu"), removeAll: (cb) => cb && cb(), create() {} },
    downloads: { onCreated: ev("downloads") },
    webRequest: { onHeadersReceived: ev("headers") },
  };
  const playlists = { "https://cdn.example/v/master.m3u8": MASTER, "https://cdn.example/live.m3u8": "#EXTM3U\n#EXTINF:4,\na.ts\n" };
  const ctx = {
    chrome, self: null, location: { origin: "chrome-extension://abc" },
    navigator: { userAgent: "TestAgent/1" },
    importScripts: () => { vm.runInContext(fs.readFileSync(ext("detect.js"), "utf8"), ctx); },
    fetch: async (url, opts = {}) => {
      if (String(url).endsWith("/ping")) return { ok: true, json: async () => ({ extension: "1.3.0" }) };
      if (String(url).endsWith("/video/options")) {
        asked.push(JSON.parse(opts.body));
        if (!app.options) return { ok: false, status: 404 };
        return { ok: true, status: 200, json: async () => app.options };
      }
      if (String(url).endsWith("/video/add")) { picks.push(JSON.parse(opts.body)); return { ok: true, status: 200, json: async () => ({ ok: true, name: "v.mp4" }) }; }
      if (String(url).endsWith("/add")) { posts.push(JSON.parse(opts.body)); return { ok: true }; }
      const text = playlists[String(url).split("?")[0]];
      return text ? { ok: true, url, text: async () => text } : { ok: false };
    },
    AbortSignal: { timeout: () => undefined },
    URL, console, setTimeout, Date, Math, JSON, Promise, Object, Array, String, Number, Set, Map, RegExp, encodeURIComponent, decodeURIComponent,
  };
  ctx.self = ctx;
  vm.createContext(ctx);
  vm.runInContext(fs.readFileSync(ext("background.js"), "utf8"), ctx);
  const fire = (name, ...args) => (listeners[name] || []).map((l) => l.fn(...args));
  const ask = (msg, sender = {}) => new Promise((resolve) => { for (const l of listeners.message) if (l.fn(msg, sender, resolve)) return; });
  const settle = () => new Promise((r) => setTimeout(r, 30));
  return { fire, ask, settle, store, badges, posts, asked, picks, injected, app, listeners };
}

const headers = (o) => Object.entries(o).map(([name, value]) => ({ name, value }));

test("background: media on a page is counted on the icon and listed", async () => {
  const s = sandbox();
  assert.equal(JSON.stringify(s.listeners.headers[0].rest[1]), "[\"responseHeaders\"]", "observation only: no blocking");
  s.fire("headers", { tabId: 7, url: "https://cdn.example/v/master.m3u8?token=1", type: "xmlhttprequest", statusCode: 200, responseHeaders: headers({ "Content-Type": "application/vnd.apple.mpegurl" }), documentUrl: "https://site.example/watch?v=1" });
  s.fire("headers", { tabId: 7, url: "https://cdn.example/v/seg1.ts", type: "media", statusCode: 200, responseHeaders: headers({ "Content-Type": "video/mp2t", "Content-Length": "999999" }) });
  s.fire("headers", { tabId: 7, url: "https://cdn.example/clip.mp4", type: "media", statusCode: 200, responseHeaders: headers({ "Content-Type": "video/mp4", "Content-Length": "8000000" }) });
  s.fire("headers", { tabId: -1, url: "https://cdn.example/other.mp4", type: "media", statusCode: 200, responseHeaders: headers({ "Content-Type": "video/mp4", "Content-Length": "8000000" }) });
  await s.settle();
  assert.equal(s.badges[7].text, "2");
  assert.equal(s.badges[7].color, "#e5a13a");
  const { items } = await s.ask({ type: "list", tabId: 7 });
  assert.deepEqual(items.map((x) => x.kind).sort(), ["hls", "media"]);
  const hls = items.find((x) => x.kind === "hls");
  assert.equal(hls.master, true);
  assert.equal(hls.height, 1080);
});

test("background: a live stream is listed but cannot be sent; a master's variants are not listed", async () => {
  const s = sandbox();
  s.fire("headers", { tabId: 3, url: "https://cdn.example/live.m3u8", type: "xmlhttprequest", statusCode: 200, responseHeaders: headers({}) });
  s.fire("headers", { tabId: 3, url: "https://cdn.example/v/master.m3u8", type: "xmlhttprequest", statusCode: 200, responseHeaders: headers({}) });
  s.fire("headers", { tabId: 3, url: "https://cdn.example/v/v360/index.m3u8", type: "xmlhttprequest", statusCode: 200, responseHeaders: headers({}) });
  await s.settle();
  const { items } = await s.ask({ type: "list", tabId: 3 });
  assert.equal(items.length, 2);
  const live = items.find((x) => x.url.endsWith("live.m3u8"));
  assert.equal(live.live, true);
  const res = await s.ask({ type: "send", tabId: 3, id: live.id });
  assert.equal(res.ok, false);
  assert.match(res.error, /Live stream/);
  assert.equal(s.posts.length, 0);
});

test("background: Download with DownLite sends the address, the page, the cookies and the title", async () => {
  const s = sandbox();
  s.fire("headers", { tabId: 7, url: "https://cdn.example/v/master.m3u8?token=1", type: "xmlhttprequest", statusCode: 200, responseHeaders: headers({ "Content-Type": "application/vnd.apple.mpegurl" }), documentUrl: "https://site.example/watch?v=1" });
  await s.settle();
  const { items } = await s.ask({ type: "list", tabId: 7 });
  const res = await s.ask({ type: "send", tabId: 7, id: items[0].id, title: "Great video page" });
  assert.equal(res.ok, true);
  assert.equal(s.posts.length, 1);
  const p = s.posts[0];
  assert.deepEqual(
    [p.url, p.referrer, p.cookies, p.userAgent, p.kind, p.title],
    ["https://cdn.example/v/master.m3u8?token=1", "https://site.example/watch?v=1", "sid=abc", "TestAgent/1", "hls", "Great video page"],
  );
});

test("background: a new page empties the list, a closed tab forgets it", async () => {
  const s = sandbox();
  s.fire("headers", { tabId: 9, url: "https://cdn.example/clip.mp4", type: "media", statusCode: 200, responseHeaders: headers({ "Content-Type": "video/mp4", "Content-Length": "8000000" }) });
  await s.settle();
  assert.equal(s.badges[9].text, "1");
  // a tab that merely toggles between loading and loaded keeps its list
  const key = "media:9";
  s.store[key][0].at = Date.now() - 60000;
  s.fire("tabs.updated", 9, { status: "loading" });
  await s.settle();
  assert.equal(s.badges[9].text, "1");
  s.store[key][0].at = Date.now();
  // a finding from the last moments survives the new page's own "loading" event...
  s.fire("tabs.updated", 9, { status: "loading", url: "https://site.example/next" });
  await s.settle();
  assert.equal(s.badges[9].text, "1");
  // ...an older one does not
  s.store[key][0].at = Date.now() - 60000;
  s.fire("tabs.updated", 9, { status: "loading", url: "https://site.example/other" });
  await s.settle();
  assert.equal(s.badges[9].text, "");
  s.fire("headers", { tabId: 9, url: "https://cdn.example/clip2.mp4", type: "media", statusCode: 200, responseHeaders: headers({ "Content-Type": "video/mp4", "Content-Length": "8000000" }) });
  await s.settle();
  s.fire("tabs.removed", 9);
  await s.settle();
  assert.equal(s.store[key], undefined);
});

test("YouTube's pieces are never listed: only its page is worth sending", () => {
  assert.equal(D.classify(resp({ url: "https://rr1---sn-abc.googlevideo.com/videoplayback?itag=137&range=0-900000", contentType: "video/mp4", contentLength: "900000" })), null);
  assert.equal(D.needsPage("https://www.youtube.com/watch?v=x"), true);
  assert.equal(D.needsPage("https://youtu.be/x"), true);
  assert.equal(D.needsPage("https://notyoutube.com/x"), false);
});

test("background: the player button sends a real file, else what the page streams, else the page", async () => {
  const tab = { id: 7, title: "Great video page", url: "https://site.example/watch?v=1" };
  // a player playing a plain file
  let s = sandbox();
  let res = await s.ask({ type: "video", src: "https://cdn.example/movie.mp4", pageUrl: tab.url }, { tab });
  assert.equal(res.ok, true);
  assert.deepEqual([s.posts[0].url, s.posts[0].kind], ["https://cdn.example/movie.mp4", "media"]);
  // a blob: player: the playlist the page loaded
  s = sandbox();
  s.fire("headers", { tabId: 7, url: "https://cdn.example/v/master.m3u8", type: "xmlhttprequest", statusCode: 200, responseHeaders: headers({ "Content-Type": "application/vnd.apple.mpegurl" }), documentUrl: tab.url });
  await s.settle();
  res = await s.ask({ type: "video", src: "blob:https://site.example/1234", pageUrl: tab.url }, { tab });
  assert.deepEqual([res.ok, s.posts[0].url, s.posts[0].kind], [true, "https://cdn.example/v/master.m3u8", "hls"]);
  // YouTube: the page, which DownLite reads itself
  s = sandbox();
  const yt = { id: 8, title: "A video - YouTube", url: "https://www.youtube.com/watch?v=abc" };
  res = await s.ask({ type: "video", src: "blob:https://www.youtube.com/5678", pageUrl: yt.url }, { tab: yt });
  assert.deepEqual([res.ok, s.posts[0].url, s.posts[0].kind], [true, "https://www.youtube.com/watch?v=abc", "page"]);
});

test("background: the player button lists the qualities, and a pick starts the download without a window", async () => {
  const yt = { id: 8, title: "(3) A video - YouTube", url: "https://www.youtube.com/watch?v=abc" };
  const s = sandbox();
  s.app.options = { ok: true, info: { source: "youtube", url: "https://www.youtube.com/watch?v=abc", page: null, title: "A video", duration: 60, options: [{ id: "299+140", label: "1080p50" }, { id: "140", label: "Audio only", audioOnly: true }] } };
  const res = await s.ask({ type: "options", src: "blob:https://www.youtube.com/5678", pageUrl: yt.url, title: yt.title }, { tab: yt });
  assert.equal(res.ok, true);
  assert.deepEqual(res.info.options.map((o) => o.id), ["299+140", "140"]);
  assert.deepEqual([s.asked[0].url, s.asked[0].kind, s.asked[0].cookies, s.asked[0].userAgent], [yt.url, "page", "sid=abc", "TestAgent/1"]);
  assert.equal(s.posts.length, 0, "nothing is handed to the window");

  const done = await s.ask({ type: "pick", target: res.target, source: res.info.source, url: res.info.url, page: res.info.page, option: "299+140", title: res.info.title });
  assert.equal(done.ok, true);
  const p = s.picks[0];
  assert.deepEqual([p.url, p.source, p.option, p.title], [yt.url, "youtube", "299+140", "A video"]);
  assert.equal(s.posts.length, 0);
});

test("background: a stream the page loaded is what the qualities are asked for, with the page as referrer", async () => {
  const tab = { id: 7, title: "Great video page", url: "https://site.example/watch?v=1" };
  const s = sandbox();
  s.app.options = { ok: true, info: { source: "hls", url: "https://cdn.example/v/master.m3u8", page: null, title: "Great video page", duration: 0, options: [{ id: "0", label: "1080p" }, { id: "1", label: "360p" }] } };
  s.fire("headers", { tabId: 7, url: "https://cdn.example/v/master.m3u8", type: "xmlhttprequest", statusCode: 200, responseHeaders: headers({ "Content-Type": "application/vnd.apple.mpegurl" }), documentUrl: tab.url });
  await s.settle();
  const res = await s.ask({ type: "options", src: "blob:https://site.example/1", pageUrl: tab.url }, { tab });
  assert.deepEqual([s.asked[0].url, s.asked[0].kind, s.asked[0].referrer, s.asked[0].title], ["https://cdn.example/v/master.m3u8", "hls", tab.url, "Great video page"]);
  await s.ask({ type: "pick", target: res.target, source: "hls", url: res.info.url, page: null, option: "1", title: res.info.title });
  assert.deepEqual([s.picks[0].kind, s.picks[0].referrer, s.picks[0].option], ["hls", tab.url, "1"]);
  // a plain file keeps the name the page gave it
  const f = sandbox();
  f.app.options = { ok: true, info: { source: "file", url: "https://cdn.example/videoplayback.mp4", page: null, title: "Great video page", options: [{ id: "0", label: "Original quality" }] } };
  const one = await f.ask({ type: "options", src: "https://cdn.example/videoplayback.mp4", pageUrl: tab.url }, { tab });
  await f.ask({ type: "pick", target: one.target, source: "file", url: one.info.url, option: "0", title: one.info.title });
  assert.deepEqual([f.asked[0].kind, f.picks[0].fileName], ["media", "Great video page.mp4"]);
});

test("background: an app that is too old or not running says so", async () => {
  const yt = { id: 8, title: "A video - YouTube", url: "https://www.youtube.com/watch?v=abc" };
  const s = sandbox(); // this app answers 404 to /video/options
  const res = await s.ask({ type: "options", src: "", pageUrl: yt.url }, { tab: yt });
  assert.equal(res.ok, false);
  assert.match(res.error, /Update DownLite/);
});

test("background: after an install or update the button is put into the pages that are already open", () => {
  const s = sandbox();
  s.fire("installed", { reason: "update" });
  assert.deepEqual(s.injected.map((o) => [o.target.tabId, o.files[0]]), [[1, "overlay.js"]], "sleeping tabs are left alone");
});
