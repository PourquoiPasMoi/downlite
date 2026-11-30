// DownLite browser integration.
// Downloads started in the browser are handed to the app over
// http://127.0.0.1:47321. If the app is not running, the browser keeps them.

const APP = "http://127.0.0.1:47321";
const DEFAULTS = { enabled: true, minSizeKb: 0, skipExt: "" };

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

async function sendToApp({ url, referrer, fileName }) {
  const body = {
    url,
    referrer: referrer || undefined,
    cookies: (await cookieHeader(url)) || undefined,
    userAgent: navigator.userAgent,
    fileName: fileName || undefined,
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

function baseName(path) {
  return (path || "").split(/[\/]/).pop();
}

// Let the app know the extension is installed (shown in its settings).
async function hello() {
  try { await fetch(`${APP}/ping`, { signal: AbortSignal.timeout(1500) }); } catch { /* app not running */ }
}
chrome.runtime.onStartup.addListener(hello);

// Right-click menu on links and media.
chrome.runtime.onInstalled.addListener(() => {
  hello();
  chrome.contextMenus.create({
    id: "downlite-link",
    title: "Download with DownLite",
    contexts: ["link", "video", "audio", "image"],
  });
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  const url = info.linkUrl || info.srcUrl;
  if (!url || !/^(https?:|magnet:)/i.test(url)) return; // magnet links go to the torrent engine
  const ok = await sendToApp({ url, referrer: info.pageUrl || tab?.url });
  if (!ok) {
    chrome.action.setBadgeText({ text: "off" });
    chrome.action.setBadgeBackgroundColor({ color: "#dc2626" });
  }
});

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
