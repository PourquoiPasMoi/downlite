const DEFAULTS = { enabled: true, minSizeKb: 0, skipExt: "" };
const el = (id) => document.getElementById(id);

chrome.storage.local.get(DEFAULTS).then((s) => {
  el("enabled").checked = s.enabled;
  el("minSizeKb").value = s.minSizeKb;
  el("skipExt").value = s.skipExt;
});
el("enabled").onchange = () => chrome.storage.local.set({ enabled: el("enabled").checked });
el("minSizeKb").onchange = () => chrome.storage.local.set({ minSizeKb: Math.max(0, Number(el("minSizeKb").value) || 0) });
el("skipExt").onchange = () => chrome.storage.local.set({ skipExt: el("skipExt").value });

fetch("http://127.0.0.1:47321/ping", { signal: AbortSignal.timeout(1500) })
  .then((r) => r.json())
  .then((j) => {
    el("status").textContent = `Connected to IDM Light ${j.version}`;
    el("status").className = "status on";
    chrome.action.setBadgeText({ text: "" });
  })
  .catch(() => {
    el("status").textContent = "IDM Light is not running";
    el("status").className = "status off";
  });
