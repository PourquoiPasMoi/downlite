// DownLite browser integration.
// Downloads started in the browser are handed to the app over
// http://127.0.0.1:47321. If the app is not running, the browser keeps them.

importScripts("detect.js");
const D = self.DownLiteDetect;

const APP = "http://127.0.0.1:47321";
const DEFAULTS = { enabled: true, minSizeKb: 0, skipExt: "", detectMedia: true };

async function settings() {
  return { ...DEFAULTS, ...(await chrome.storage.local.get(DEFAULTS)) };
}

async function cookieHeader(url) {
  try {
    const list = await chrome.cookies.getAll({ url });
    return list.map((c) => `${c.name}=${c.value}`).join("; ");
  } catch {
    return "";
  }
}

async function sendToApp({ url, referrer, fileName, kind, title }) {
  const body = {
    url,
    referrer: referrer || undefined,
    cookies: (await cookieHeader(url)) || undefined,
    userAgent: navigator.userAgent,
    fileName: fileName || undefined,
    kind: kind || undefined,
    title: title || undefined,
  };
  try {
    const res = await fetch(`${APP}/add`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-DownLite": "1" },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(3000),
    });
    return res.ok;
  } catch {
    return false;
  }
}

/** Ask the app something and wait for its answer (reading a video page takes a moment). */
async function askApp(path, body) {
  try {
    const res = await fetch(`${APP}${path}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-DownLite": "1" },
      body: JSON.stringify({ ...body, cookies: (await cookieHeader(body.url)) || undefined, userAgent: navigator.userAgent }),
      signal: AbortSignal.timeout(60000),
    });
    if (res.status === 404) return { ok: false, error: "Update DownLite: this needs version 2.1 or newer" };
    if (!res.ok) return { ok: false, error: "DownLite could not read this video" };
    return await res.json();
  } catch (e) {
    return { ok: false, error: e?.name === "TimeoutError" ? "DownLite took too long to answer" : "DownLite is not running" };
  }
}

function baseName(path) {
  return (path || "").split(/[\/]/).pop();
}

// Let the app know the extension is installed (shown in its settings). The
// app also says which extension version it carries: when it is newer, the
// app has already written the new files to this folder, so reload once.
const newer = (a, b) => {
  const pa = String(a).split(".").map(Number), pb = String(b).split(".").map(Number);
  for (let i = 0; i < 3; i++) if ((pa[i] || 0) !== (pb[i] || 0)) return (pa[i] || 0) > (pb[i] || 0);
  return false;
};
async function hello() {
  try {
    const j = await (await fetch(`${APP}/ping`, { signal: AbortSignal.timeout(1500) })).json();
    const mine = chrome.runtime.getManifest().version;
    if (j.extension && newer(j.extension, mine)) {
      const { reloadedFor } = await chrome.storage.local.get("reloadedFor");
      if (reloadedFor !== j.extension) {
        await chrome.storage.local.set({ reloadedFor: j.extension });
        chrome.runtime.reload();
      }
    }
  } catch { /* app not running */ }
}
chrome.runtime.onStartup.addListener(hello);
hello(); // every time the service worker wakes up

// Right-click menu on links and media.
chrome.runtime.onInstalled.addListener(() => {
  hello();
  // Pages that were open before the extension was installed or updated have
  // no button, or one that is cut off from the extension: put the new one in.
  chrome.tabs.query({ url: ["http://*/*", "https://*/*"] }, (tabs) => {
    for (const t of tabs || []) {
      if (t.discarded || t.id === undefined) continue;
      chrome.scripting?.executeScript({ target: { tabId: t.id, allFrames: true }, files: ["overlay.js"] }).catch(() => {});
    }
  });
  // drop menu items of older versions (they were still called "IDM Light")
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: "downlite-link",
      title: "Download with DownLite",
      contexts: ["link", "video", "audio", "image"],
    });
  });
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  let ok;
  if ((info.mediaType === "video" || info.mediaType === "audio") && !info.linkUrl) {
    // A player's own source is often a blob: (the page feeds it in pieces),
    // so pick what the page really streams, or hand over the page itself.
    ok = (await sendVideo({ tab, src: info.srcUrl, pageUrl: info.frameUrl || info.pageUrl || tab?.url })).ok;
  } else {
    const url = info.linkUrl || info.srcUrl;
    if (!url || !/^(https?:|magnet:)/i.test(url)) return; // magnet links go to the torrent engine
    ok = await sendToApp({ url, referrer: info.pageUrl || tab?.url });
  }
  if (!ok) {
    chrome.action.setBadgeText({ text: "off" });
    chrome.action.setBadgeBackgroundColor({ color: "#dc2626" });
  }
});

/**
 * What to download for a video the person pointed at (the button on the
 * player, the right-click menu, the popup). In order: the player's own file
 * when it is a real address; what this page was seen streaming (a playlist
 * first, else the biggest file); the page itself, which DownLite reads
 * (YouTube and the like). Returns { url, kind, referrer, title, fileName } or
 * { error }.
 */
async function videoTarget({ tab, src, pageUrl, title }) {
  title = tab?.title || title || "";
  const referrer = pageUrl || tab?.url;
  if (src && /^https?:/i.test(src) && !D.needsPage(src)) {
    const ext = (new URL(src).pathname.split(".").pop() || "").toLowerCase();
    const kind = ext === "m3u8" ? "hls" : ext === "mpd" ? "dash" : "media";
    const item = { url: src, kind, ext: kind === "media" ? ext : undefined };
    return { url: src, kind, referrer, title, fileName: kind === "media" ? D.fileNameFor(item, title) : undefined };
  }
  const page = pageUrl || tab?.url || "";
  if (tab?.id !== undefined && !D.needsPage(page)) {
    const list = D.visible(await serial(() => readList(tab.id)));
    const usable = list.filter((x) => !D.needsPage(x.url));
    const streams = usable.filter((x) => x.kind === "hls" || x.kind === "dash");
    const files = usable.filter((x) => x.kind === "media").sort((a, b) => (b.size || 0) - (a.size || 0));
    const pick = streams.find((x) => !D.blocked(x)) || files[0] || streams[0];
    if (pick) {
      if (D.blocked(pick)) return { error: D.blocked(pick) };
      return {
        url: pick.url,
        kind: pick.kind,
        referrer: pick.pageUrl || referrer,
        title,
        fileName: pick.kind === "media" ? D.fileNameFor(pick, title) : undefined,
      };
    }
  }
  if (!/^https?:/i.test(page)) return { error: "DownLite cannot save this video" };
  return { url: page, kind: "page", referrer, title };
}

/** Hand the video to DownLite's window (the right-click menu: there is nowhere to ask for the quality). */
async function sendVideo(q) {
  const t = await videoTarget(q);
  if (t.error) return { ok: false, error: t.error };
  const ok = await sendToApp(t);
  if (!ok) return { ok, error: "DownLite is not running" };
  return { ok, note: t.kind === "page" ? "Sent to DownLite: it opens there" : "Sent to DownLite" };
}

/** The qualities of the video, for the list on the player and in the popup. */
async function videoOptions(q) {
  const t = await videoTarget(q);
  if (t.error) return { ok: false, error: t.error };
  const res = await askApp("/video/options", { url: t.url, kind: t.kind, referrer: t.referrer, title: t.title });
  if (!res?.ok) return { ok: false, error: res?.error || "DownLite could not read this video" };
  return { ok: true, info: res.info, target: t };
}

/** Download the quality that was picked. DownLite starts it without showing a window. */
async function videoPick(m) {
  const t = m.target || {};
  const stream = m.source === "hls" || m.source === "dash";
  return askApp("/video/add", {
    url: m.url,
    kind: stream ? m.source : undefined,
    referrer: m.page || t.referrer,
    title: m.title || t.title,
    // a plain file keeps the name the page gave it
    fileName: m.source === "file" && !m.page ? t.fileName : undefined,
    source: m.source,
    option: m.option,
    page: m.page || undefined,
  });
}

// Take over downloads the browser starts.
chrome.downloads.onCreated.addListener(async (item) => {
  const s = await settings();
  if (!s.enabled || item.state !== "in_progress") return;
  const url = item.finalUrl || item.url;
  if (!/^https?:/i.test(url)) return; // blob:, data:, file: stay in the browser

  if (s.minSizeKb > 0 && item.totalBytes > 0 && item.totalBytes < s.minSizeKb * 1024) return;
  const ext = (baseName(item.filename) || new URL(url).pathname).split(".").pop().toLowerCase();
  const skip = s.skipExt.split(/[\s,]+/).map((e) => e.replace(/^\./, "").toLowerCase()).filter(Boolean);
  if (ext && skip.includes(ext)) return;

  const ok = await sendToApp({ url, referrer: item.referrer, fileName: baseName(item.filename) });
  if (ok) {
    try {
      await chrome.downloads.cancel(item.id);
      await chrome.downloads.erase({ id: item.id });
    } catch { /* already finished */ }
    chrome.action.setBadgeText({ text: "" });
  } else {
    chrome.action.setBadgeText({ text: "off" });
    chrome.action.setBadgeBackgroundColor({ color: "#dc2626" });
  }
});

// ---------------------------------------------------------------------------
// Video and stream detection.
//
// The browser tells us about each response (webRequest, observation only: we
// never block or change a request). Media found on a page is kept per tab in
// session storage, because this worker sleeps and wakes. The icon shows how
// many there are; the popup lists them with a button each.

const tabKey = (tabId) => `media:${tabId}`;
const FRESH_MS = 2500; // things found this recently survive the tab's own "loading" event

let queue = Promise.resolve();
function serial(fn) {
  const run = queue.then(fn, fn);
  queue = run.catch(() => {});
  return run;
}

async function readList(tabId) {
  try {
    const o = await chrome.storage.session.get(tabKey(tabId));
    return o[tabKey(tabId)] || [];
  } catch {
    return [];
  }
}
async function writeList(tabId, list) {
  try {
    if (list.length) await chrome.storage.session.set({ [tabKey(tabId)]: list });
    else await chrome.storage.session.remove(tabKey(tabId));
  } catch { /* storage unavailable: the badge still works for this run */ }
  const n = D.visible(list).length;
  try {
    await chrome.action.setBadgeText({ tabId, text: n ? String(n) : "" });
    if (n) {
      await chrome.action.setBadgeBackgroundColor({ tabId, color: "#e5a13a" });
      if (chrome.action.setBadgeTextColor) await chrome.action.setBadgeTextColor({ tabId, color: "#1c1205" });
    }
  } catch { /* the tab is gone */ }
}

/** The playlist's own words: master or not, live, protected, quality, length. */
async function look(item) {
  try {
    const res = await fetch(item.url, { credentials: "include", signal: AbortSignal.timeout(6000) });
    if (!res.ok) return {};
    const text = (await res.text()).slice(0, 2 * 1024 * 1024);
    return D.inspect(text, item.kind, res.url || item.url);
  } catch {
    return {};
  }
}

function onResponse(d) {
  if (d.tabId < 0) return;
  if (d.initiator && d.initiator === location.origin) return; // our own request
  const h = (name) => (d.responseHeaders || []).find((x) => x.name.toLowerCase() === name)?.value;
  const found = D.classify({
    url: d.url,
    type: d.type,
    status: d.statusCode,
    contentType: h("content-type"),
    contentLength: h("content-length"),
    contentRange: h("content-range"),
  });
  if (!found) return;
  serial(async () => {
    if (!(await settings()).detectMedia) return;
    let list = await readList(d.tabId);
    const known = list.find((x) => x.key === D.keyOf(d.url));
    const item = {
      id: known?.id || `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 7)}`,
      url: d.url,
      kind: found.kind,
      ext: found.ext,
      mime: found.mime,
      size: found.size,
      at: Date.now(),
      pageUrl: d.documentUrl || d.initiator || "",
    };
    list = D.addItem(list, item);
    await writeList(d.tabId, list);
    // playlists: find out what they are (once)
    if ((found.kind === "hls" || found.kind === "dash") && !known?.inspected) {
      const info = await look(item);
      list = await readList(d.tabId);
      const now = list.find((x) => x.key === D.keyOf(d.url));
      if (now) {
        Object.assign(now, info, { inspected: true });
        await writeList(d.tabId, list);
      }
    }
  });
}

chrome.webRequest.onHeadersReceived.addListener(
  onResponse,
  { urls: ["http://*/*", "https://*/*"], types: ["main_frame", "sub_frame", "xmlhttprequest", "media", "other", "object"] },
  ["responseHeaders"]
);

// A new page in a tab (its address changes) starts a new list; a closed tab
// drops it. A tab that only toggles between loading and loaded keeps its list.
chrome.tabs.onUpdated.addListener((tabId, change) => {
  if (change.status !== "loading" || !change.url) return;
  serial(async () => {
    const list = (await readList(tabId)).filter((x) => Date.now() - x.at < FRESH_MS);
    await writeList(tabId, list);
  });
});
chrome.tabs.onRemoved.addListener((tabId) => {
  serial(() => chrome.storage.session.remove(tabKey(tabId)).catch(() => {}));
});

chrome.runtime.onMessage.addListener((msg, _sender, reply) => {
  if (msg?.type === "list") {
    serial(() => readList(msg.tabId)).then((list) => reply({ items: D.visible(list) }));
    return true;
  }
  if (msg?.type === "options" || msg?.type === "pick") {
    (async () => {
      if (msg.type === "pick") return videoPick(msg);
      // from the player button the sender is the tab; from the popup, the tab is named
      let tab = _sender.tab;
      if (!tab && msg.tabId !== undefined) { try { tab = await chrome.tabs.get(msg.tabId); } catch { /* closed */ } }
      return videoOptions({ tab, src: msg.src, pageUrl: msg.pageUrl || tab?.url, title: msg.title });
    })().then(reply, () => reply({ ok: false, error: "Could not reach DownLite" }));
    return true;
  }
  if (msg?.type === "video") {
    (async () => {
      // from the player button the sender is the tab; from the popup, the tab is named
      let tab = _sender.tab;
      if (!tab && msg.tabId !== undefined) { try { tab = await chrome.tabs.get(msg.tabId); } catch { /* closed */ } }
      return sendVideo({ tab, src: msg.src, pageUrl: msg.pageUrl || tab?.url, title: msg.title });
    })().then(reply, () => reply({ ok: false, error: "Could not reach DownLite" }));
    return true;
  }
  if (msg?.type === "send") {
    (async () => {
      const list = await readList(msg.tabId);
      const item = list.find((x) => x.id === msg.id);
      if (!item) return reply({ ok: false, error: "This video is no longer on the page" });
      if (D.blocked(item)) return reply({ ok: false, error: D.blocked(item) });
      let tab = null;
      try { tab = await chrome.tabs.get(msg.tabId); } catch { /* closed */ }
      const title = msg.title || tab?.title || "";
      const ok = await sendToApp({
        url: item.url,
        referrer: item.pageUrl || tab?.url,
        fileName: item.kind === "media" ? D.fileNameFor(item, title) : undefined,
        kind: item.kind,
        title,
      });
      reply({ ok, error: ok ? "" : "DownLite is not running" });
    })();
    return true;
  }
  return false;
});
