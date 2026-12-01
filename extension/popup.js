const DEFAULTS = { enabled: true, minSizeKb: 0, skipExt: "", detectMedia: true, videoButton: true };
const D = self.DownLiteDetect;
const el = (id) => document.getElementById(id);

chrome.storage.local.get(DEFAULTS).then((s) => {
  el("enabled").checked = s.enabled;
  el("detectMedia").checked = s.detectMedia;
  el("videoButton").checked = s.videoButton;
  el("minSizeKb").value = s.minSizeKb;
  el("skipExt").value = s.skipExt;
});
el("enabled").onchange = () => chrome.storage.local.set({ enabled: el("enabled").checked });
el("detectMedia").onchange = () => chrome.storage.local.set({ detectMedia: el("detectMedia").checked });
el("videoButton").onchange = () => chrome.storage.local.set({ videoButton: el("videoButton").checked });
el("minSizeKb").onchange = () => chrome.storage.local.set({ minSizeKb: Math.max(0, Number(el("minSizeKb").value) || 0) });
el("skipExt").onchange = () => chrome.storage.local.set({ skipExt: el("skipExt").value });

function setStatus(text, cls) {
  el("status").textContent = text;
  el("status").className = `pill ${cls}`;
}
fetch("http://127.0.0.1:47321/ping", { signal: AbortSignal.timeout(1500) })
  .then((r) => r.json())
  .then((j) => {
    setStatus(`Connected, ${j.version}`, "on");
    chrome.action.setBadgeText({ text: "" });
  })
  .catch(() => setStatus("DownLite is not running", "off"));

function node(tag, cls, text) {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (text !== undefined) n.textContent = text;
  return n;
}

function itemEl(tab, x) {
  const box = node("div", "item");
  const head = node("div", "grow");
  const title = node("div", "title", tab.title || x.url);
  title.title = tab.title || x.url;
  head.append(title, node("div", "meta", D.describe(x)));
  const why = D.blocked(x);
  const btn = node("button", "primary", "Download with DownLite");
  const msg = node("div", why ? "note bad" : "note", why);
  msg.hidden = !why;
  btn.disabled = !!why;
  btn.onclick = async () => {
    btn.disabled = true;
    btn.textContent = "Sending";
    msg.hidden = true;
    msg.className = "note";
    const res = await chrome.runtime.sendMessage({ type: "send", tabId: tab.id, id: x.id, title: tab.title });
    if (res?.ok) {
      btn.textContent = "Sent to DownLite";
      msg.textContent = "Choose the quality in the DownLite window";
      msg.hidden = false;
      setTimeout(() => { btn.textContent = "Download with DownLite"; btn.disabled = false; }, 2500);
    } else {
      btn.textContent = "Download with DownLite";
      btn.disabled = false;
      msg.textContent = res?.error || "Could not reach DownLite";
      msg.className = "note bad";
      msg.hidden = false;
    }
  };
  box.append(head, btn, msg);
  return box;
}

async function showMedia() {
  const list = el("media");
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  list.replaceChildren();
  if (!tab || !/^https?:/i.test(tab.url || "")) {
    list.append(node("div", "empty", "Open a web page with a video to see it here."));
    return;
  }
  const res = await chrome.runtime.sendMessage({ type: "list", tabId: tab.id });
  const items = res?.items || [];
  if (!items.length) {
    list.append(node("div", "empty", "No video or audio found on this page yet. Press play on the video, then open this window again."));
    return;
  }
  for (const x of items) list.append(itemEl(tab, x));
}
showMedia();
