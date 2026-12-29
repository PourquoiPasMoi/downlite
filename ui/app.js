// DownLite UI. It talks to the Rust engine only through `api` and the two
// events below, so the whole interface can be replaced without touching Rust.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

// The clipboard is read and written by the app itself, never through the
// browser engine, which would show its own permission prompt.
const clip = {
  read: () => invoke("clipboard_read"),
  write: (text) => invoke("clipboard_write", { text }),
};

const api = {
  probe: (url, headers, login) => invoke("probe_url", { url, headers, login }),
  inspectStream: (url, headers, login) => invoke("inspect_stream", { url, headers, login }),
  addStream: (request) => invoke("add_stream", { request }),
  pickFolder: (title, start) => invoke("pick_folder", { title, start }),
  videoInfo: (url, headers, kind, title) => invoke("video_info", { url, headers, kind, title }),
  addVideo: (request) => invoke("add_video", { request }),
  add: (url, fileName, saveDir, start, headers, expectedHash, login) =>
    invoke("add_download", { url, fileName, saveDir, start, headers, expectedHash, login }),
  grab: (url, headers, follow) => invoke("grab_link", { url, headers, follow }),
  addGrabbed: (files, saveDir, headers, start) => invoke("add_grabbed", { files, saveDir, headers, start }),
  setLogin: (id, login) => invoke("set_download_login", { id, login }),
  listLogins: () => invoke("list_logins"),
  forgetLogin: (host) => invoke("forget_login", { host }),
  setLimit: (id, kbps) => invoke("set_download_limit", { id, kbps }),
  verifyChecksum: (id) => invoke("verify_checksum", { id }),
  cancelChecksum: (id) => invoke("cancel_checksum", { id }),
  checksumState: (id) => invoke("checksum_state", { id }),
  getFinishAction: () => invoke("get_finish_action"),
  setFinishAction: (action) => invoke("set_finish_action", { action }),
  powerPending: () => invoke("power_pending"),
  cancelPower: () => invoke("cancel_power_action"),
  list: () => invoke("list_downloads"),
  start: (id) => invoke("start_download", { id }),
  stop: (id) => invoke("pause_download", { id }),
  restart: (id) => invoke("restart_download", { id }),
  startAll: () => invoke("start_all"),
  stopAll: () => invoke("pause_all"),
  remove: (id, deleteFile) => invoke("remove_download", { id, deleteFile }),
  removeCompleted: () => invoke("remove_completed"),
  updateUrl: (id, url) => invoke("update_url", { id, url }),
  openFile: (id) => invoke("open_file", { id }),
  openFolder: (id) => invoke("open_folder", { id }),
  getSettings: () => invoke("get_settings"),
  saveSettings: (settings) => invoke("update_settings", { settings }),
  quit: () => invoke("quit_app"),
  version: () => invoke("app_version"),
  checkUpdate: () => invoke("check_update"),
  installUpdate: () => invoke("install_update"),
  listTorrents: () => invoke("list_torrents"),
  addTorrent: (source, start) => invoke("add_torrent", { source, start }),
  addTorrentFile: (bytes, start) => invoke("add_torrent_file", { bytes, start }),
  startupSources: () => invoke("startup_sources"),
  extInfo: () => invoke("extension_info"),
  extSave: () => invoke("save_extension"),
  extOpenFolder: () => invoke("open_extension_folder"),
  openBrowserExt: (browser) => invoke("open_browser_extensions", { browser }),
  torrentPeers: (id) => invoke("torrent_peers", { id }),
  refreshPeers: (id) => invoke("refresh_torrent_peers", { id }),
  torrentFiles: (id) => invoke("torrent_files", { id }),
  setTorrentFiles: (id, files, start) => invoke("set_torrent_files", { id, files, start }),
  playTorrentFile: (id, file) => invoke("play_torrent_file", { id, file }),
  magnetStatus: () => invoke("magnet_handler_status"),
  openDefaultApps: () => invoke("open_default_apps"),
  pickBackup: (save) => invoke("pick_backup_path", { save }),
  exportData: (path) => invoke("export_data", { path }),
  importData: (path) => invoke("import_data", { path }),
};
// Events: "downloads:update" and "torrents:update" (full lists),
// "checksum:update" (progress and result of a checksum calculation),
// "finish:changed" (the when-everything-finishes choice) and "power:changed"
// (a sleep or shut down is counting down),
// "external:add" (from the browser, the clipboard or a second launch) and
// "torrent:choose" (a torrent with several files was added: pick the files).

const $ = (s) => document.querySelector(s);
const $$ = (s) => [...document.querySelectorAll(s)];
const state = { items: [], http: [], torrents: [], filter: "all", selected: null, settings: null, query: "", sort: null };
function mergeItems() {
  state.items = [...state.http, ...state.torrents].sort((a, b) => a.createdAt - b.createdAt);
}

// ---------- formatting ----------
function fmtBytes(n) {
  if (n == null) return "?";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i === 0 ? 0 : n < 10 ? 2 : 1)} ${u[i]}`;
}
function fmtTime(s) {
  if (s == null) return "";
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
}
function fmtDate(ms) {
  const d = new Date(ms);
  const today = new Date();
  if (d.toDateString() === today.toDateString()) {
    return d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit", hour12: false });
  }
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}
// "1.13 / 4.70 GB": both numbers in the unit of the total.
function fmtPair(done, total) {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let t = total;
  while (t >= 1024 && i < u.length - 1) { t /= 1024; i++; }
  const k = 1024 ** i;
  const digits = i === 0 || t >= 100 ? 0 : t >= 10 ? 1 : 2; // keep the column narrow
  const f = (n) => (n / k).toFixed(digits);
  return `${f(done)} / ${f(total)} ${u[i]}`;
}
function esc(s) {
  return String(s ?? "").replace(/[&<>"']/g, (c) =>
    ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}
// Icons are inlined from their <symbol>, so parts with a class (a trash lid,
// a clock hand) can move on hover. One cached string per icon.
const ICONS = new Map();
function iconInner(name) {
  if (!ICONS.has(name)) ICONS.set(name, document.getElementById(`i-${name}`)?.innerHTML ?? "");
  return ICONS.get(name);
}
const icon = (name) => `<svg class="i" viewBox="0 0 24 24" aria-hidden="true">${iconInner(name)}</svg>`;
function inlineIcons(root = document) {
  for (const use of root.querySelectorAll("svg.i > use")) {
    const name = use.getAttribute("href").replace("#i-", "");
    const svg = use.parentNode;
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("aria-hidden", "true");
    svg.innerHTML = iconInner(name);
  }
}
// The app mark lives once, in <template id="logo-tpl">.
const logoHTML = () => document.getElementById("logo-tpl").innerHTML;
function stampLogos(root = document) {
  for (const slot of root.querySelectorAll("[data-logo]")) if (!slot.firstElementChild) slot.innerHTML = logoHTML();
}
inlineIcons();
stampLogos();

// Write to the DOM only when the value changed: a progress tick then costs a
// few comparisons instead of restyling every row.
function setText(el, v) {
  v = v ?? "";
  if (el._t !== v) { el._t = v; el.textContent = v; }
}
function setHTML(el, v) {
  if (el._h !== v) { el._h = v; el.innerHTML = v; }
}
function setTitle(el, v) {
  v = v ?? "";
  if (el._ti !== v) { el._ti = v; el.title = v; }
}
function setShown(el, on) {
  if (el._s !== on) { el._s = on; el.style.display = on ? "" : "none"; }
}
function setClass(el, v) {
  if (el._c !== v) { el._c = v; el.className = v; }
}
const isTorrent = (d) => d.kind === "torrent";
// Categories come from the settings (editable); these built-in names and
// icons are only used until the settings have arrived.
const GENERAL = "General";
const TORRENTS = "Torrents";
const DEFAULT_ICONS = { Compressed: "package", Documents: "doc", Music: "music", Programs: "app", Video: "film", [GENERAL]: "file", [TORRENTS]: "magnet" };
let extMap = new Map();   // file type -> category name
let catIcons = new Map(); // category name -> icon
function rebuildCategoryRules() {
  extMap = new Map();
  catIcons = new Map([[GENERAL, "file"], [TORRENTS, "magnet"]]);
  for (const c of state.settings?.categories ?? []) {
    catIcons.set(c.name, c.icon || "tag");
    for (const e of c.extensions) if (!extMap.has(e)) extMap.set(e, c.name); // the first category listing a type wins
  }
}
/** The category of a download, from its file type under the current rules. */
function catOf(d) {
  if (isTorrent(d)) return TORRENTS;
  if (!state.settings?.categories) return d.category;
  const m = /\.([^.\\/]+)$/.exec(d.fileName);
  return (m && extMap.get(m[1].toLowerCase())) || GENERAL;
}
const catIcon = (name) => catIcons.get(name) ?? DEFAULT_ICONS[name] ?? "file";
const isPending = (d) => d.id.startsWith("tp:");
// A magnet link, or an address / path of a .torrent file.
const isTorrentSource = (s) => /^magnet:\?/i.test(s) || /^https?:\/\/[^?#\s]+\.torrent([?#].*)?$/i.test(s);
const isTorrentPath = (s) => /^[a-z]:\\.+\.torrent$/i.test(s) || /^\\\\.+\.torrent$/i.test(s);
const isActive = (d) => ["connecting", "downloading"].includes(d.status);
// a finished torrent can be resumed to share it, and stopped while it shares
const canResume = (d) => ["paused", "error", "waiting"].includes(d.status) && !(isPending(d) && d.status === "error")
  || (isTorrent(d) && d.status === "completed" && !d.seeding);
const canStop = (d) => (["queued", "connecting", "downloading", "waiting"].includes(d.status) && !d.stopping) || !!d.seeding;
function percent(d) {
  if (d.totalSize) return Math.min(100, (d.downloaded / d.totalSize) * 100);
  return d.status === "completed" ? 100 : 0;
}
const selectedItem = () => state.items.find((x) => x.id === state.selected);

// ---------- search and sort ----------
// The sort is remembered between runs; the search text is not.
const SORT_STORE = "downlite.sort";
// first click on a column sorts this way (name reads A to Z, the rest biggest or newest first)
const SORT_DEFAULT_DIR = { name: "asc", size: "desc", progress: "desc", speed: "desc", date: "desc" };
function loadSort() {
  try {
    const v = JSON.parse(localStorage.getItem(SORT_STORE));
    if (v && v.key in SORT_DEFAULT_DIR && (v.dir === "asc" || v.dir === "desc")) return { key: v.key, dir: v.dir };
  } catch { /* nothing saved, or storage not available */ }
  return { key: "date", dir: "desc" };
}
state.sort = loadSort();
function saveSort() {
  try { localStorage.setItem(SORT_STORE, JSON.stringify(state.sort)); } catch { /* not remembered */ }
}
const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
const STATUS_RANK = { downloading: 0, connecting: 1, waiting: 2, queued: 3, paused: 4, error: 5, completed: 6 };
// negative: a before b, when sorting ascending
const SORTERS = {
  name: (a, b) => collator.compare(a.fileName, b.fileName),
  size: (a, b) => (a.totalSize ?? a.downloaded ?? 0) - (b.totalSize ?? b.downloaded ?? 0),
  progress: (a, b) => percent(a) - percent(b) || (STATUS_RANK[b.status] ?? 9) - (STATUS_RANK[a.status] ?? 9),
  speed: (a, b) => (a.speed || 0) - (b.speed || 0) || (a.uploadSpeed || 0) - (b.uploadSpeed || 0),
  date: (a, b) => a.createdAt - b.createdAt,
};
function sortRows(rows) {
  const { key, dir } = state.sort;
  const sign = dir === "asc" ? 1 : -1;
  const by = SORTERS[key];
  // ties keep the newest first, so the order stays steady while numbers move
  return rows.sort((a, b) => sign * by(a, b) || b.createdAt - a.createdAt || (a.id < b.id ? 1 : -1));
}
/** Every word of the search has to appear in the name or the address. */
let queryWords = [];
function setQuery(q) {
  state.query = q;
  queryWords = q.toLowerCase().split(/\s+/).filter(Boolean);
}
function searchOk(d) {
  if (!queryWords.length) return true;
  const hay = `${d.fileName}\n${d.url}`.toLowerCase();
  return queryWords.every((w) => hay.includes(w));
}
function renderSortHeads() {
  for (const b of $$(".list-head [data-sort]")) {
    const on = b.dataset.sort === state.sort.key;
    b.setAttribute("aria-sort", on ? (state.sort.dir === "asc" ? "ascending" : "descending") : "none");
  }
}

// ---------- rendering ----------
function matches(d, f) {
  if (f === "all") return true;
  if (f === "finished") return d.status === "completed";
  if (f === "unfinished") return d.status !== "completed";
  if (f === "active") return isActive(d) || d.status === "queued" || d.status === "waiting";
  if (f.startsWith("cat:")) return catOf(d) === f.slice(4);
  return true;
}

const visualState = (d) => (d.stopping ? "stopping" : d.seeding ? "seeding" : d.status);

/** Status cell: [dot] label [pct], plus a bar for anything unfinished. */
function statusParts(d) {
  const pct = `${percent(d).toFixed(1)}%`;
  switch (visualState(d)) {
    case "stopping": return { dot: false, text: "Stopping", pct, bar: true };
    case "downloading": return { dot: false, text: "", pct, bar: true };
    case "connecting":
      if (isTorrent(d)) return { dot: false, text: d.totalSize ? "Checking files" : "Getting file list", pct: "", bar: true };
      return { dot: false, text: "Connecting", pct: "", bar: true };
    case "seeding": return { dot: true, text: "Seeding", pct: "", bar: false };
    case "queued": return { dot: false, text: "Queued", pct: d.downloaded ? pct : "", bar: true };
    case "waiting": return { dot: false, text: "Reconnecting", pct: d.downloaded ? pct : "", bar: true };
    case "paused": return { dot: false, text: isPending(d) ? "Choose files" : "Stopped", pct: d.totalSize && !isPending(d) ? pct : "", bar: !isPending(d) };
    case "completed": return { dot: true, text: "Complete", pct: "", bar: false };
    case "error": return { dot: true, text: "Failed", pct: "", bar: false };
    default: return { dot: false, text: d.status, pct: "", bar: false };
  }
}
function sizeText(d) {
  if (d.totalSize == null) return isPending(d) ? "" : fmtBytes(d.downloaded);
  if (isPending(d)) return fmtBytes(d.totalSize); // waiting for the file pick
  return d.status === "completed" ? fmtBytes(d.totalSize) : fmtPair(d.downloaded, d.totalSize);
}
/** Gaps in the row bar where the file is split between connections. */
function ticksHTML(d) {
  if (!d.totalSize || d.segments.length < 2) return "";
  return d.segments.slice(1)
    .map((s) => `<span class="tick" style="left:${((s.start / d.totalSize) * 100).toFixed(3)}%"></span>`)
    .join("");
}

function rowEl(d) {
  const el = document.createElement("div");
  el.dataset.id = d.id;
  el.setAttribute("role", "row");
  el.innerHTML = `
    <div class="c-name"><div class="name"><span class="ftype">${icon(catIcon(catOf(d)))}</span><span></span></div></div>
    <div class="c-size num"></div>
    <div class="c-progress"><div class="status">
      <div class="status-line"><span class="dot"></span><span class="txt"></span><span class="pct"></span></div>
      <div class="bar"><div class="fill"></div><div class="ticks"></div></div>
    </div></div>
    <div class="c-speed num"></div>
    <div class="c-eta num"></div>
    <div class="c-date"></div>`;
  const c = el.children;
  el._r = {
    ftype: el.querySelector(".ftype > svg"),
    name: el.querySelector(".name > span:last-child"), nameCell: c[0], size: c[1], prog: c[2],
    dot: el.querySelector(".dot"), txt: el.querySelector(".txt"), pct: el.querySelector(".pct"),
    bar: el.querySelector(".bar"), fill: el.querySelector(".bar .fill"), ticks: el.querySelector(".ticks"),
    speed: c[3], eta: c[4], date: c[5],
  };
  return el;
}

/** Update a row in place, so the progress fill slides instead of jumping. */
function updateRow(el, d) {
  const r = el._r;
  setClass(el, `item st-${visualState(d)}${d.id === state.selected ? " selected" : ""}${el._enter ? " enter" : ""}`);
  setText(r.name, d.fileName);
  setTitle(r.nameCell, d.fileName);
  const ic = catIcon(catOf(d));
  if (r.ftype._ic !== ic) { r.ftype._ic = ic; r.ftype.innerHTML = iconInner(ic); }
  setText(r.size, sizeText(d));
  const p = statusParts(d);
  setShown(r.dot, p.dot);
  setText(r.txt, p.text);
  setText(r.pct, p.pct);
  setTitle(r.prog, d.status === "error" || d.status === "waiting" ? d.error ?? "" : "");
  setShown(r.bar, p.bar);
  const tf = `scaleX(${percent(d) / 100})`;
  if (r.fill._tf !== tf) { r.fill._tf = tf; r.fill.style.transform = tf; }
  const key = `${d.segments.length}:${d.totalSize}`;
  if (r.ticks.dataset.key !== key) { r.ticks.dataset.key = key; r.ticks.innerHTML = ticksHTML(d); }
  if (isTorrent(d) && (d.speed || d.uploadSpeed)) {
    r.speed._t = undefined;
    setHTML(r.speed, `<span class="sp2"><span>↓ ${d.speed ? `${fmtBytes(d.speed)}/s` : "0"}</span><span class="up">↑ ${d.uploadSpeed ? `${fmtBytes(d.uploadSpeed)}/s` : "0"}</span></span>`);
  } else {
    r.speed._h = undefined;
    setText(r.speed, d.speed ? `${fmtBytes(d.speed)}/s` : "");
  }
  setText(r.eta, fmtTime(d.eta));
  setText(r.date, fmtDate(d.createdAt));
}

// Renders are batched into one animation frame and skipped while the window
// is hidden; the list is caught up when it shows again.
let renderQueued = false;
function render() {
  if (renderQueued) return;
  renderQueued = true;
  requestAnimationFrame(() => {
    renderQueued = false;
    if (document.hidden) { render.stale = true; return; }
    renderNow();
  });
}
document.addEventListener("visibilitychange", () => {
  if (document.hidden) return;
  if (render.stale) { render.stale = false; render(); }
  refresh().catch(() => {});
});

const rowEls = new Map(); // id -> row element, reused across renders
const els = {
  rows: $("#rows"), empty: $("#empty"), emptyTitle: $("#empty-title"), emptyBody: $("#empty-body"),
  emptyKeys: $("#empty-keys"), addEmpty: $("#btn-add-empty"), total: $("#total-speed"),
  filters: [],
};
function collectFilters() {
  els.filters = $$("#sidebar [data-filter]").map((a) => ({
    a, f: a.dataset.filter, count: a.querySelector(".count"),
    cat: a.dataset.filter.startsWith("cat:") ? a.dataset.filter.slice(4) : null,
  }));
}
collectFilters();

/** The sidebar's category buttons, from the settings. */
function buildCategoryNav() {
  const cats = state.settings?.categories;
  if (!cats) return;
  const nav = $("#cat-nav");
  const list = [...cats.map((c) => ({ name: c.name, icon: c.icon || "tag" })), { name: GENERAL, icon: "file" }, { name: TORRENTS, icon: "magnet" }];
  nav.replaceChildren(...list.map(({ name, icon: ic }) => {
    const b = document.createElement("button");
    b.type = "button";
    b.dataset.filter = `cat:${name}`;
    b.title = name;
    b.innerHTML = `${icon(ic)}<span class="nav-label"></span><span class="count"></span>`;
    b.querySelector(".nav-label").textContent = name;
    return b;
  }));
  if (state.filter.startsWith("cat:") && !list.some((x) => `cat:${x.name}` === state.filter)) state.filter = "all";
  for (const b of $$("#sidebar [data-filter]")) b.classList.toggle("active", b.dataset.filter === state.filter);
  collectFilters();
}
/** The category rules changed: the sidebar and the row icons follow. */
function applyCategories() {
  rebuildCategoryRules();
  buildCategoryNav();
  render();
}
let firstRender = true;

function renderNow() {
  const rows = sortRows(state.items.filter((d) => matches(d, state.filter) && searchOk(d)));
  const body = els.rows;
  const ids = rows.map((d) => d.id).join(",");
  if (body.dataset.ids !== ids) {
    body.dataset.ids = ids;
    const keep = new Set();
    let prev = null;
    for (const d of rows) {
      let el = rowEls.get(d.id);
      if (!el) {
        el = rowEl(d);
        rowEls.set(d.id, el);
        if (!firstRender) {
          el._enter = true; // slide in once, then drop the class
          setTimeout(() => { el._enter = false; el.classList.remove("enter"); el._c = undefined; }, 400);
        }
      }
      keep.add(d.id);
      const want = prev ? prev.nextSibling : body.firstChild;
      if (el !== want) body.insertBefore(el, want);
      prev = el;
    }
    for (const [id, el] of rowEls) {
      if (!keep.has(id)) {
        el.remove();
        if (!state.items.some((x) => x.id === id)) rowEls.delete(id);
      }
    }
  }
  firstRender = false;
  for (const d of rows) updateRow(rowEls.get(d.id), d);

  const empty = rows.length === 0;
  els.empty.classList.toggle("hidden", !empty);
  if (empty) {
    const label = els.filters.find((x) => x.f === state.filter)?.a.querySelector(".nav-label")?.textContent;
    const none = state.items.length === 0;
    const searching = queryWords.length > 0;
    setText(els.emptyTitle, none ? "No downloads yet" : searching ? "No matches" : `Nothing in ${label}`);
    setText(els.emptyBody, none
      ? "Paste a link or magnet link anywhere in this window, drop a .torrent file here, or send one from the browser extension"
      : searching
        ? `Nothing in ${state.filter === "all" ? "your downloads" : label} matches "${state.query.trim()}". Check the spelling, or clear the search`
        : "Downloads in this group show up here");
    els.addEmpty.classList.toggle("hidden", !none);
    els.emptyKeys.classList.toggle("hidden", !none);
  }

  // counts per filter in one pass over the list
  const counts = Object.fromEntries(els.filters.map((x) => [x.f, 0]));
  let total = 0;
  for (const d of state.items) {
    total += d.speed || 0;
    if (!searchOk(d)) continue;
    const cat = catOf(d);
    for (const x of els.filters) if (x.cat !== null ? x.cat === cat : matches(d, x.f)) counts[x.f]++;
  }
  for (const x of els.filters) setText(x.count, counts[x.f] ? String(counts[x.f]) : "");
  setHTML(els.total, total ? `${icon("down")}${fmtBytes(total)}/s` : "");

  renderDetails();
  updateButtons();
}

function renderDetails() {
  const d = selectedItem();
  $("#details").classList.toggle("hidden", !d);
  if (!d) return;
  setText($("#d-name"), d.fileName);
  setTitle($("#d-name"), d.fileName);
  const label = {
    downloading: d.speed ? `${fmtBytes(d.speed)}/s${d.eta != null ? ` · ${fmtTime(d.eta)} left` : ""}` : "Downloading",
    connecting: isTorrent(d) ? (d.totalSize ? "Checking files" : "Getting file list") : "Connecting",
    queued: "Queued",
    waiting: "Waiting for the connection to come back. Resume tries again now",
    paused: isPending(d) ? "Waiting for you to choose files" : "Stopped",
    completed: "Complete",
    error: d.error ? `Failed: ${d.error}` : "Failed",
  }[d.status];
  Checksum.show(d);
  syncLimit(d);
  setText($("#d-state"), d.stopping ? "Stopping" : d.seeding ? `Seeding · ${fmtBytes(d.uploadSpeed)}/s up` : label);
  setTitle($("#d-state"), d.error ?? "");
  const torrent = isTorrent(d);
  $(".facts").classList.toggle("is-torrent", torrent);
  setText($("#d-url-label"), torrent ? "Source" : "Address");
  setText($("#d-url"), d.url);
  setTitle($("#d-url"), d.url);
  const path = torrent ? d.saveDir : `${d.saveDir}\\${d.fileName}`;
  setText($("#d-path"), path);
  setTitle($("#d-path"), path);
  setText($("#d-resume-label"), torrent ? "Peers" : "Resume");
  setText($("#d-resume"), torrent
    ? `${d.connections} connected · ${d.seeds} seeds · ${d.peersSeen} found`
    : d.stream ? "Supported: every finished part is kept, so a stopped download carries on from there"
    : d.resumable ? "Supported" : "Not supported, one connection, restarts from zero");
  setShown($("#d-note-label"), !!d.note);
  setShown($("#d-note"), !!d.note);
  setText($("#d-note"), d.note ?? "");
  if (torrent) {
    setText($("#d-speeds"), `↓ ${fmtBytes(d.speed)}/s   ↑ ${fmtBytes(d.uploadSpeed)}/s`);
    setText($("#d-upload"), d.uploaded && d.totalSize
      ? `${fmtBytes(d.uploaded)} sent · ratio ${(d.uploaded / d.totalSize).toFixed(2)}`
      : `${fmtBytes(d.uploaded)} sent`);
  }
  $("#d-peers").classList.toggle("hidden", !torrent || isPending(d));
  const ready = torrent && !isPending(d);
  const choosing = isPending(d) && d.status === "paused"; // file list known, nothing picked yet
  $("#d-files").classList.toggle("hidden", !choosing && !(ready && d.filesTotal > 1));
  const playBtn = $("#d-play");
  playBtn.classList.toggle("hidden", !ready || d.playFile == null);
  playBtn.disabled = playing.has(d.id);
  setText(playBtn.querySelector("span"), playing.has(d.id) ? "Preparing" : "Play");
  const seedBtn = $("#d-seed");
  const canSeed = torrent && d.status === "completed";
  seedBtn.classList.toggle("hidden", !canSeed);
  if (canSeed) {
    setText(seedBtn.querySelector("span"), d.seeding ? "Stop seeding" : "Start seeding");
    setTitle(seedBtn, d.seeding ? "Stop seeding" : "Start seeding");
  }
  setHTML($("#flow-legend"), torrent
    ? `<i class="sw sw-total"></i>download <i class="sw sw-up"></i>upload`
    : `<i class="sw sw-total"></i>total <i class="sw sw-conn"></i>each connection`);
  if (torrent && Peers.id !== d.id) Peers.select(d);
  $("#d-open").disabled = d.status !== "completed";
  $("#d-login").classList.toggle("hidden", torrent || d.status !== "error" || !String(d.error ?? "").startsWith("Login required"));
  $("#d-url-btn").classList.toggle("hidden", torrent);
  $("#d-url-btn").disabled = isActive(d) || d.status === "completed";

  const total = d.totalSize || 0;
  setText($("#d-map-title"), torrent ? "Files" : "File map");
  const n = d.segments.length;
  const some = torrent && d.filesTotal > n ? `${n} of ${d.filesTotal} files` : `${n} file${n === 1 ? "" : "s"}`;
  setText($("#d-conns"), torrent
    ? `${some}${isActive(d) ? ` · ${d.connections} peers` : ""}`
    : d.stream ? (isActive(d) ? `${d.connections} connections` : "Downloaded in parts")
    : isActive(d) ? `${d.connections} connections · ${n} segments` : `${n} segments`);
  setText($("#d-progress"), total ? `${fmtBytes(d.downloaded)} · ${percent(d).toFixed(1)}%` : fmtBytes(d.downloaded));
  setText($("#d-total"), total ? fmtBytes(total) : "");

  $(".filemap").classList.toggle("hidden", !total || d.segments.length === 0);
  Flow.select(d.id, isActive(d) || !!d.seeding);
  setText($("#flow-pct"), total ? `${percent(d).toFixed(1)}%` : "");

  // File map: one block per segment, filled from its start; the bright line
  // is where a connection is writing right now.
  const map = $("#d-segbar");
  map.classList.toggle("idle", !isActive(d));
  const segs = total ? d.segments : [];
  const key = `${d.id}:${segs.map((s) => s.start).join(",")}`;
  if (map.dataset.key !== key) {
    map.dataset.key = key;
    map.innerHTML = segs.map((s) => {
      const left = (s.start / total) * 100;
      const width = ((s.end - s.start) / total) * 100;
      return `<div class="seg" style="left:${left}%;width:${width}%"${s.name ? ` title="${esc(s.name)}"` : ""}><div class="fill"></div><div class="head"></div></div>`;
    }).join("");
  }
  [...map.children].forEach((el, i) => {
    const s = segs[i];
    const len = s.end - s.start;
    const f = len > 0 ? Math.min(1, s.downloaded / len) : 1;
    el.querySelector(".fill").style.transform = `scaleX(${f})`;
    const head = el.querySelector(".head");
    head.style.display = isActive(d) && f > 0 && f < 1 ? "" : "none";
    head.style.left = `${f * 100}%`;
  });
}

// ---------- checksum (details panel) ----------
// SHA-256, SHA-1 and MD5 of a finished file, calculated by the engine in the
// background. The expected value is compared here, as it is typed.
const Checksum = (() => {
  const self = { id: null, st: null, expected: "", hashOk: null };
  const root = $("#d-checksum");
  const input = $("#cs-expected");
  const NAMES = { sha256: "SHA-256", sha1: "SHA-1", md5: "MD5" };
  const BY_LEN = { 64: "sha256", 40: "sha1", 32: "md5" };
  /** A pasted checksum: spaces, colons and a "sha256:" tag are ignored; its length tells the type. */
  function parse(text) {
    let s = text.trim();
    const tag = /^([a-z][a-z0-9-]{1,7}):(.{9,})$/i.exec(s);
    if (tag && !/^[0-9a-f]+$/i.test(tag[1])) s = tag[2];
    const hex = s.replace(/[\s:-]/g, "").toLowerCase();
    return /^[0-9a-f]+$/.test(hex) && BY_LEN[hex.length] ? { algo: BY_LEN[hex.length], hex } : null;
  }
  function verdict() {
    const typed = input.value.trim();
    const res = self.st?.result;
    if (typed) {
      const exp = parse(typed);
      if (!exp) return { text: "That is not a SHA-256, SHA-1 or MD5 value", cls: "", hit: null };
      if (res) {
        return res[exp.algo] === exp.hex
          ? { text: `Matches the file (${NAMES[exp.algo]})`, cls: "ok", hit: exp.algo }
          : { text: `Does not match the file (${NAMES[exp.algo]})`, cls: "bad", hit: null };
      }
      // the value given when adding was already checked when the download finished
      if (self.hashOk != null && self.expectedHex === exp.hex) {
        return self.hashOk
          ? { text: `Matches the file (${NAMES[exp.algo]}), checked when the download finished`, cls: "ok", hit: null }
          : { text: `Does not match the file (${NAMES[exp.algo]}), checked when the download finished`, cls: "bad", hit: null };
      }
      return { text: self.st?.running ? "Comparing when the calculation is done" : "Press Calculate to compare", cls: "", hit: null };
    }
    if (self.checking) return { text: "Checking the checksum you gave when adding", cls: "", hit: null };
    if (self.hashOk === true) return { text: "Matches the checksum you gave when adding", cls: "ok", hit: null };
    if (self.hashOk === false) return { text: "Does not match the checksum you gave when adding", cls: "bad", hit: null };
    return { text: "", cls: "", hit: null };
  }
  function paint() {
    const st = self.st;
    const running = !!st?.running;
    setShown($("#cs-cancel"), running);
    $("#cs-run").disabled = running;
    setText($("#cs-run").lastChild, st?.result ? "Calculate again" : "Calculate");
    setShown($("#cs-bar"), running);
    const frac = st?.total ? Math.min(1, st.done / st.total) : 0;
    const tf = `scaleX(${frac})`;
    const fill = $("#cs-fill");
    if (fill._tf !== tf) { fill._tf = tf; fill.style.transform = tf; }
    setText($("#cs-pct"), running ? `${Math.floor(frac * 100)}%` : "");
    const res = st?.result;
    setShown($("#cs-list"), !!res);
    const v = verdict();
    for (const row of $$("#cs-list .cs-row")) {
      const k = row.dataset.h;
      setText(row.querySelector(".cs-val"), res?.[k] ?? "");
      row.classList.toggle("hit", v.hit === k);
    }
    const vEl = $("#cs-verdict");
    setText(vEl, st?.error && st.error !== "Cancelled" ? st.error : v.text);
    setClass(vEl, `cs-verdict ${st?.error && st.error !== "Cancelled" ? "bad" : v.cls}`.trim());
  }
  async function load(id) {
    try {
      const st = await api.checksumState(id);
      if (self.id === id) { self.st = st; paint(); }
    } catch { /* download removed meanwhile */ }
  }
  /** Called with the selected download every time the panel is drawn. */
  self.show = (d) => {
    const on = !isTorrent(d) && d.status === "completed";
    root.classList.toggle("hidden", !on);
    if (!on) { self.id = null; return; }
    if (self.id !== d.id) {
      self.id = d.id;
      self.st = null;
      input.value = d.expectedHash || "";
      load(d.id);
    }
    self.hashOk = d.hashOk;
    self.expectedHex = d.expectedHash || "";
    self.checking = d.hashChecking;
    paint();
  };
  /** Back from being hidden: progress events were skipped meanwhile. */
  self.sync = () => { if (self.id && self.st?.running) load(self.id); };
  input.addEventListener("input", paint);
  $("#cs-run").onclick = async () => {
    if (!self.id) return;
    self.st = { running: true, done: 0, total: 0 };
    paint();
    await guard(api.verifyChecksum(self.id));
    load(self.id);
  };
  $("#cs-cancel").onclick = () => self.id && guard(api.cancelChecksum(self.id));
  $("#cs-list").addEventListener("click", async (e) => {
    const b = e.target.closest(".cs-copy");
    if (!b) return;
    const key = b.closest(".cs-row").dataset.h;
    const value = self.st?.result?.[key];
    if (!value) return;
    try { await clip.write(value); toast(`${NAMES[key]} copied`); } catch { toast("Could not copy"); }
  });
  listen("checksum:update", (e) => {
    if (e.payload.id === self.id) { self.st = e.payload; paint(); }
  });
  return self;
})();

// A download's own speed limit; the tighter of it and the global limit applies.
function syncLimit(d) {
  const show = !isTorrent(d) && d.status !== "completed";
  for (const el of [$("#d-limit-label"), $("#d-limit-row")]) el.classList.toggle("hidden", !show);
  if (!show) return;
  const lim = $("#d-limit");
  const server = d.speedLimitKbps || 0;
  // follow the engine, but never overwrite what is being typed
  if (lim._for !== d.id || (lim._server !== server && document.activeElement !== lim)) {
    lim._for = d.id;
    lim.value = server || "";
  }
  lim._server = server;
}
async function applyLimit() {
  const d = selectedItem();
  if (!d || isTorrent(d)) return;
  const lim = $("#d-limit");
  const kbps = Math.max(0, Math.floor(Number(lim.value) || 0));
  lim.value = kbps || "";
  if ((await guard(api.setLimit(d.id, kbps))) === undefined) return;
  lim._server = kbps;
  toast(kbps ? `This download is limited to ${fmtBytes(kbps * 1024)}/s` : "No limit of its own on this download");
}
$("#d-limit-set").onclick = applyLimit;
$("#d-limit").addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); applyLimit(); } });

function updateButtons() {
  const d = selectedItem();
  $("#btn-resume").disabled = !d || !canResume(d);
  $("#btn-stop").disabled = !d || !canStop(d);
  $("#btn-delete").disabled = !d;
  $("#btn-stop-all").disabled = !state.items.some(canStop);
  $("#btn-resume-all").disabled = !state.items.some(canResume);
  $("#btn-delete-done").disabled = !state.items.some((x) => x.status === "completed");
}

function renderScheduleBadge() {
  const s = state.settings?.schedule;
  $("#sched-badge").classList.toggle("hidden", !s?.enabled);
  if (s?.enabled) $("#sched-time").textContent = s.stopEnabled ? `${s.startTime}–${s.stopTime}` : s.startTime;
}

function toast(msg) {
  const t = $("#toast");
  t.textContent = msg;
  t.classList.remove("hidden", "out");
  t.style.animation = "none";
  void t.offsetWidth; // restart the entrance for a new message
  t.style.animation = "";
  clearTimeout(toast._t);
  clearTimeout(toast._h);
  toast._t = setTimeout(() => {
    t.classList.add("out");
    toast._h = setTimeout(() => t.classList.add("hidden"), 200);
  }, 4000);
}
async function guard(p) {
  try { return await p; } catch (e) { toast(String(e)); return undefined; }
}

// ---------- actions ----------
const actions = {
  open: (d) => guard(api.openFile(d.id)),
  folder: (d) => guard(api.openFolder(d.id)),
  resume: (d) => guard(api.start(d.id)),
  stop: (d) => guard(api.stop(d.id)),
  restart: (d) => guard(api.restart(d.id)),
  limit: () => { const el = $("#d-limit"); el.scrollIntoView({ block: "nearest" }); el.focus(); el.select(); },
  copy: async (d) => { await clip.write(d.url); toast(isTorrent(d) ? "Magnet link copied" : "Address copied"); },
  address: (d) => openUrlDialog(d),
  delete: (d) => openDelete(d),
};

$("#rows").addEventListener("click", (e) => {
  const tr = e.target.closest("[data-id]");
  if (!tr) return;
  state.selected = tr.dataset.id;
  render();
});
$("#rows").addEventListener("dblclick", (e) => {
  const tr = e.target.closest("[data-id]");
  const d = tr && state.items.find((x) => x.id === tr.dataset.id);
  if (!d) return;
  if (d.status === "completed") actions.open(d);
  else if (canResume(d)) actions.resume(d);
  else if (canStop(d)) actions.stop(d);
});

// Right-click menu
const ctx = $("#ctx");
$("#rows").addEventListener("contextmenu", (e) => {
  const tr = e.target.closest("[data-id]");
  if (!tr) return;
  e.preventDefault();
  state.selected = tr.dataset.id;
  renderNow();
  const d = selectedItem();
  const enable = {
    open: d.status === "completed",
    folder: true,
    resume: canResume(d),
    stop: canStop(d),
    limit: !isTorrent(d) && d.status !== "completed",
    restart: !isActive(d) && !isTorrent(d),
    copy: true,
    address: !isActive(d) && d.status !== "completed" && !isTorrent(d),
    delete: true,
  };
  ctx.querySelectorAll("button").forEach((b) => (b.disabled = !enable[b.dataset.act]));
  ctx.classList.remove("hidden");
  const { innerWidth: W, innerHeight: H } = window;
  const r = ctx.getBoundingClientRect();
  ctx.style.left = `${Math.min(e.clientX, W - r.width - 4)}px`;
  ctx.style.top = `${Math.min(e.clientY, H - r.height - 4)}px`;
});
ctx.addEventListener("click", (e) => {
  const b = e.target.closest("button");
  if (!b || b.disabled) return;
  ctx.classList.add("hidden");
  const d = selectedItem();
  if (d) actions[b.dataset.act](d);
});
document.addEventListener("click", (e) => { if (!ctx.contains(e.target)) ctx.classList.add("hidden"); });
window.addEventListener("blur", () => ctx.classList.add("hidden"));

// one listener for the whole sidebar: the category buttons are rebuilt from the settings
$("#sidebar").addEventListener("click", (e) => {
  const a = e.target.closest("[data-filter]");
  if (!a) return;
  $$("#sidebar [data-filter]").forEach((x) => x.classList.toggle("active", x === a));
  state.filter = a.dataset.filter;
  render();
});

// column headers: click sorts, click again flips
$(".list-head").addEventListener("click", (e) => {
  const b = e.target.closest("[data-sort]");
  if (!b) return;
  const key = b.dataset.sort;
  state.sort = key === state.sort.key
    ? { key, dir: state.sort.dir === "asc" ? "desc" : "asc" }
    : { key, dir: SORT_DEFAULT_DIR[key] };
  saveSort();
  renderSortHeads();
  render();
});
renderSortHeads();

// search box
const searchBox = $("#search");
function focusSearch() { searchBox.focus(); searchBox.select(); }
searchBox.addEventListener("input", () => { setQuery(searchBox.value); render(); });
$("#search-clear").onclick = () => { searchBox.value = ""; setQuery(""); render(); searchBox.focus(); };
searchBox.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    e.stopPropagation();
    if (searchBox.value) { searchBox.value = ""; setQuery(""); render(); } else searchBox.blur();
  } else if (e.key === "ArrowDown" || e.key === "ArrowUp" || e.key === "Enter") {
    // on to the list, with the first match selected
    const first = els.rows.firstElementChild?.dataset.id;
    if (first) { e.preventDefault(); state.selected = first; $("#list").focus({ preventScroll: true }); renderNow(); }
  }
});

$("#btn-resume").onclick = () => selectedItem() && actions.resume(selectedItem());
$("#btn-stop").onclick = () => selectedItem() && actions.stop(selectedItem());
const allMenu = $("#allmenu");
const setAllMenu = (open) => {
  allMenu.classList.toggle("hidden", !open);
  $("#btn-all").setAttribute("aria-expanded", String(open));
};
$("#btn-all").onclick = (e) => { e.stopPropagation(); setAllMenu(allMenu.classList.contains("hidden")); };
allMenu.addEventListener("click", () => setAllMenu(false));
document.addEventListener("click", (e) => { if (!e.target.closest(".menu-wrap")) setAllMenu(false); });
$("#sched-badge").onclick = () => $("#btn-scheduler").click();
$("#btn-resume-all").onclick = () => guard(api.startAll());
$("#btn-stop-all").onclick = () => guard(api.stopAll());
$("#btn-delete").onclick = () => selectedItem() && openDelete(selectedItem());
$("#btn-delete-done").onclick = async () => {
  const n = await guard(api.removeCompleted());
  if (n != null) toast(`${n} finished download${n === 1 ? "" : "s"} cleared from the list`);
};
$("#d-open").onclick = () => selectedItem() && actions.open(selectedItem());
$("#d-folder").onclick = () => selectedItem() && actions.folder(selectedItem());
$("#d-url-btn").onclick = () => selectedItem() && openUrlDialog(selectedItem());
$("#d-login").onclick = async () => {
  const d = selectedItem();
  if (!d) return;
  let host = d.url;
  try { host = new URL(d.url).host; } catch { /* shown as typed */ }
  const login = await askLogin({ host });
  if (login) {
    await guard(api.setLogin(d.id, login));
    await refresh();
  }
};
$("#d-seed").onclick = () => {
  const d = selectedItem();
  if (d) (d.seeding ? actions.stop(d) : actions.resume(d));
};

// ---------- torrent peers (details panel) ----------
const Peers = (() => {
  const self = { id: null };
  let busy = false;
  function rowsHTML(list) {
    return list.map((p) => `<tr title="Received ${fmtBytes(p.downloaded)} · sent ${fmtBytes(p.uploaded)}">
      <td title="${esc(p.addr)}">${esc(p.addr)}<span class="kind">${esc(p.kind)}</span></td>
      <td class="p-client" title="${esc(p.client)}">${esc(p.client || "Unknown")}</td>
      <td class="num">${p.downSpeed ? `${fmtBytes(p.downSpeed)}/s` : ""}</td>
      <td class="num up">${p.upSpeed ? `${fmtBytes(p.upSpeed)}/s` : ""}</td>
    </tr>`).join("");
  }
  async function poll() {
    const d = selectedItem();
    if (busy || document.hidden || !d || !isTorrent(d) || isPending(d) || $("#details").classList.contains("hidden")) return;
    const live = ["downloading", "connecting"].includes(d.status) || d.seeding;
    $("#d-refresh-peers").disabled = !live;
    if (!live) {
      $("#d-peer-rows").innerHTML = "";
      $("#d-peer-count").textContent = "";
      $("#d-peer-empty").textContent = d.status === "completed" ? "Finished. Press Start seeding to share it with others" : "Resume the torrent to connect to peers";
      return;
    }
    busy = true;
    try {
      const list = await api.torrentPeers(d.id);
      if (selectedItem()?.id !== d.id) return;
      $("#d-peer-rows").innerHTML = rowsHTML(list);
      $("#d-peer-count").textContent = `${list.length} connected · ${d.seeds} seeds`;
      $("#d-peer-empty").textContent = list.length ? "" : "Looking for peers";
    } catch { /* torrent removed meanwhile */ } finally { busy = false; }
  }
  self.select = (d) => { self.id = d.id; $("#d-peer-rows").innerHTML = ""; poll(); };
  setInterval(poll, 1000);
  $("#d-refresh-peers").onclick = async () => {
    const d = selectedItem();
    if (!d) return;
    const b = $("#d-refresh-peers");
    b.disabled = true;
    const ok = await guard(api.refreshPeers(d.id));
    if (ok !== undefined) toast("Looking for peers again on trackers, DHT and the local network");
    setTimeout(() => (b.disabled = false), 3000);
  };
  return self;
})();

// ---------- torrent files: pick what to download, play a media file ----------
// librqbit can skip files but has no per-file priority, so a file is either
// downloaded or not. Play is the one way to rush a file: it reads the file in
// order and the engine fetches the pieces around the read position first.
const playing = new Set(); // torrent ids with a Play in progress
async function playFile(d, file) {
  if (playing.has(d.id)) return false;
  playing.add(d.id);
  render();
  try {
    await api.playTorrentFile(d.id, file);
    toast("Opening your player. It plays while the file downloads");
    return true;
  } catch (e) {
    toast(String(e));
    return false;
  } finally {
    playing.delete(d.id);
    render();
  }
}
$("#d-play").onclick = () => { const d = selectedItem(); if (d && d.playFile != null) playFile(d, d.playFile); };

const Files = (() => {
  const dlg = $("#dlg-files");
  const list = $("#files-list");
  const self = { id: null, mode: "manage", rows: [] };
  const queue = [];
  let timer = 0;
  const checks = () => [...list.querySelectorAll("input[type=checkbox]")];
  const pct = (r) => (r.size ? Math.min(100, Math.floor((r.downloaded / r.size) * 100)) : 100);

  function rowHTML(r) {
    const slash = r.name.lastIndexOf("/");
    const dir = slash >= 0 ? r.name.slice(0, slash + 1) : "";
    const base = r.name.slice(slash + 1);
    const play = self.mode === "manage" && r.media
      ? `<button type="button" class="btn ghost small-btn" data-play="${r.index}" title="Play while it downloads">${icon("play")}Play</button>`
      : "";
    return `<label class="frow" role="listitem" title="${esc(r.name)}">
      <input type="checkbox" data-i="${r.index}" ${r.selected ? "checked" : ""} />
      <span class="fname"><span class="fdir">${esc(dir)}</span>${esc(base)}</span>
      <span class="mono muted fsize">${fmtBytes(r.size)}</span>
      <span class="mono fpct" data-pct="${r.index}"></span>
      <span class="fplay">${play}</span>
    </label>`;
  }
  function patchProgress() {
    for (const r of self.rows) {
      const el = list.querySelector(`[data-pct="${r.index}"]`);
      if (el) setText(el, self.mode === "manage" && r.selected && r.size ? (pct(r) >= 100 ? "Done" : `${pct(r)}%`) : "");
    }
  }
  function summary() {
    const on = checks();
    let n = 0, bytes = 0;
    for (const c of on) if (c.checked) { n++; bytes += self.rows.find((r) => r.index === Number(c.dataset.i))?.size ?? 0; }
    setText($("#files-sum"), `${n} of ${on.length} selected · ${fmtBytes(bytes)}`);
    const all = $("#files-all");
    all.checked = n === on.length && n > 0;
    all.indeterminate = n > 0 && n < on.length;
    $("#files-ok").disabled = n === 0;
  }
  function paint() {
    list.innerHTML = self.rows.map(rowHTML).join("");
    patchProgress();
    summary();
  }
  async function load(first) {
    const rows = await api.torrentFiles(self.id);
    if (first) { self.rows = rows; paint(); return; }
    // while open, only progress moves; the ticks belong to the person
    const sel = new Map(checks().map((c) => [Number(c.dataset.i), c.checked]));
    self.rows = rows.map((r) => ({ ...r, selected: sel.has(r.index) ? sel.get(r.index) : r.selected }));
    patchProgress();
  }
  async function open(id, mode) {
    const d = state.items.find((x) => x.id === id);
    self.id = id;
    self.mode = mode;
    $("#files-title").textContent = mode === "add" ? "Choose files to download" : "Files";
    setText($("#files-sub"), mode === "add"
      ? `${d?.fileName ?? "This torrent"} has several files. Nothing is created on disk until you press Download. Cancel leaves it in the list, press Resume there to choose again`
      : "Files that are not ticked are skipped, and the totals and progress count only the ticked ones");
    $("#files-ok").textContent = mode === "add" ? "Download selected" : "Save";
    $("#files-error").classList.add("hidden");
    list.innerHTML = "";
    try { await load(true); } catch (e) { toast(String(e)); return next(); }
    if (!dlg.open) dlg.showModal();
    clearInterval(timer);
    if (mode === "manage") timer = setInterval(() => { if (!document.hidden) load(false).catch(() => {}); }, 1500);
    list.scrollTop = 0;
  }
  function next() {
    const id = queue.shift();
    if (id) open(id, "add");
  }
  self.choose = (id) => { if (dlg.open) queue.push(id); else open(id, "add"); };
  self.manage = (id) => open(id, "manage");
  // the torrent was removed (or replaced) while its dialog was open
  self.check = () => { if (dlg.open && self.id && !state.items.some((x) => x.id === self.id)) dlg.close(); };

  list.addEventListener("change", (e) => {
    const c = e.target.closest("input[type=checkbox]");
    if (!c) return;
    const r = self.rows.find((x) => x.index === Number(c.dataset.i));
    if (r) r.selected = c.checked;
    summary();
    patchProgress();
  });
  list.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-play]");
    if (!b) return;
    e.preventDefault();
    const d = state.items.find((x) => x.id === self.id);
    if (!d || b.disabled) return;
    b.disabled = true;
    const idx = Number(b.dataset.play);
    if (await playFile(d, idx)) {
      // playing a skipped file selects it
      const c = list.querySelector(`input[data-i="${idx}"]`);
      if (c) { c.checked = true; c.dispatchEvent(new Event("change", { bubbles: true })); }
    }
    b.disabled = false;
  });
  $("#files-all").addEventListener("change", (e) => {
    checks().forEach((c) => { c.checked = e.target.checked; });
    self.rows.forEach((r) => { r.selected = e.target.checked; });
    summary();
    patchProgress();
  });
  $("#files-cancel").onclick = () => dlg.close();
  dlg.addEventListener("close", () => { clearInterval(timer); setTimeout(next, 150); });
  $("#files-ok").onclick = async () => {
    const files = checks().filter((c) => c.checked).map((c) => Number(c.dataset.i));
    $("#files-ok").disabled = true;
    try {
      const nid = await api.setTorrentFiles(self.id, files, self.mode === "add");
      if (self.mode === "add" && nid) state.selected = nid;
      dlg.close();
      await refresh();
    } catch (e) {
      $("#files-error").textContent = String(e);
      $("#files-error").classList.remove("hidden");
      $("#files-ok").disabled = false;
    }
  };
  return self;
})();
$("#d-files").onclick = () => {
  const d = selectedItem();
  if (d) (isPending(d) ? Files.choose : Files.manage)(d.id);
};
listen("torrent:choose", async (e) => {
  await refresh(); // the new torrent has to be in the list before its dialog opens
  state.selected = e.payload.id;
  render();
  Files.choose(e.payload.id);
});

// ---------- login prompt ----------
// A server that wants a user name and password (HTTP Basic) makes the engine
// answer with an error that has extra parts after a separator: the sentence,
// "login", the server, the realm and whether a login was just refused.
function loginRequest(err) {
  const p = String(err).split("\u001f");
  return p[1] === "login" ? { host: p[2], realm: p[3], rejected: p[4] === "1" } : null;
}
const dlgLogin = $("#dlg-login");
let loginDone = null;
/** Ask for a user name and password. Resolves {user, password, remember}, or null when cancelled. */
function askLogin({ host, realm = "", rejected = false }) {
  if (loginDone) loginDone(null);
  $("#login-sub").textContent = `${host || "This server"} asks for a user name and password${realm ? ` ("${realm}")` : ""}.`;
  $("#login-host").textContent = host;
  $("#login-user").value = "";
  $("#login-pass").value = "";
  $("#login-remember").checked = false;
  const err = $("#login-error");
  err.textContent = "The server refused that user name or password. Try again.";
  err.classList.toggle("hidden", !rejected);
  return new Promise((resolve) => {
    loginDone = resolve;
    dlgLogin.showModal();
    $("#login-user").focus();
  });
}
function finishLogin(ok) {
  const done = loginDone;
  loginDone = null;
  const result = ok && $("#login-user").value
    ? { user: $("#login-user").value, password: $("#login-pass").value, remember: $("#login-remember").checked }
    : null;
  $("#login-pass").value = "";
  if (dlgLogin.open) dlgLogin.close();
  if (done) done(result);
}
$("#login-ok").onclick = () => {
  if (!$("#login-user").value) { $("#login-user").focus(); return; }
  finishLogin(true);
};
$("#login-cancel").onclick = () => finishLogin(false);
dlgLogin.addEventListener("cancel", (e) => { e.preventDefault(); finishLogin(false); });
dlgLogin.addEventListener("keydown", (e) => { if (e.key === "Enter" && e.target.matches("input[type=text], input[type=password]")) { e.preventDefault(); $("#login-ok").click(); } });
/** Run `attempt(login)` and, when the server wants a login, ask for it and run it again. */
async function withLogin(attempt, login = null) {
  for (let i = 0; i < 4; i++) {
    try {
      return await attempt(login);
    } catch (e) {
      const need = loginRequest(e);
      if (!need) throw e;
      const got = await askLogin(need);
      if (!got) throw "A login is needed for this address";
      login = got;
    }
  }
  throw "The server keeps refusing that login";
}

// ---------- add dialog ----------
const dlgAdd = $("#dlg-add");
let addLogin = null;     // the login typed for this dialog, once the server asked
let probed = null;       // ProbeInfo for the single checked link
let addHeaders = null;   // Cookie/Referer/User-Agent from the browser
let addKind = null;      // what the browser extension found: hls | dash | media
let addTitle = null;     // the title of the page it was found on
let streamInfo = null;   // the qualities of the checked stream address
let videoInfo = null;    // the qualities of the video behind the checked address (YouTube, a page)

function urlsFromBox() {
  return $("#add-urls").value.split(/\s+/).map((s) => s.trim()).filter(Boolean);
}
// Links in any text: the dropped link, a copied paragraph, a .txt list.
const LINK_RE = /(?:https?:\/\/|magnet:\?)[^\s<>"'`\u2018\u2019\u201c\u201d]+/gi;
function extractLinks(text) {
  const found = new Set();
  const lines = String(text ?? "").split(/\r?\n/).filter((l) => !/^\s*#/.test(l)); // list files may have # comments
  for (const m of lines.join("\n").matchAll(LINK_RE)) {
    let u = m[0].replace(/[.,;:!?]+$/, "");
    // a closing bracket with no opening one belongs to the sentence, not the link
    while (/[)\]}]$/.test(u) && (u.match(/[(\[{]/g) || []).length < (u.match(/[)\]}]/g) || []).length) u = u.slice(0, -1);
    if (u.length > 12) found.add(u);
  }
  return [...found];
}
/** Put links into the Add dialog: open it with them, or add to what is already typed. */
function addLinks(links, note) {
  if (!links.length) { toast("No links found"); return; }
  if (!dlgAdd.open) {
    openAdd({ url: links.join("\n") });
    toast(note || `${links.length} link${links.length === 1 ? "" : "s"} ready to add`);
    return;
  }
  const have = urlsFromBox();
  const fresh = links.filter((u) => !have.includes(u));
  const all = [...have, ...fresh];
  $("#add-urls").value = all.join("\n");
  $("#add-urls").rows = all.length > 3 ? 6 : 3;
  probed = null;
  $("#add-info").classList.add("hidden");
  addError("");
  const dup = links.length - fresh.length;
  toast(`${note || `${fresh.length} link${fresh.length === 1 ? "" : "s"} added`}${dup ? ` (${dup} already in the box)` : ""}`);
}
function addError(msg) {
  $("#add-error").textContent = msg || "";
  $("#add-error").classList.toggle("hidden", !msg);
}
async function openAdd({ url = "", headers = null, fileName = null, fromBrowser = false, kind = null, title = null } = {}) {
  probed = null;
  addLogin = null;
  addHeaders = headers;
  addKind = kind;
  addTitle = title;
  resetStream();
  $("#add-title").textContent = fromBrowser ? (headers?.length ? "Download from browser" : "Download copied address") : "Add download";
  $("#add-urls").value = url;
  $("#add-urls").rows = urlsFromBox().length > 3 ? 6 : 3;
  $("#add-info").classList.add("hidden");
  $("#add-hash").value = "";
  addError("");
  if (!url) {
    try {
      const copied = (await clip.read()).trim();
      if (/^https?:\/\/\S+$/i.test(copied) || /^magnet:\?\S+$/i.test(copied)) $("#add-urls").value = copied;
    } catch { /* clipboard not available */ }
  }
  if (!dlgAdd.open) dlgAdd.showModal();
  $("#add-urls").focus();
  // A video on a page that plays it in pieces (YouTube and the like): the
  // address is the page, and DownLite lists the qualities of the video on it.
  if (kind === "page") $("#add-title").textContent = "Video from browser";
  if (urlsFromBox().length === 1) {
    const info = await checkLink();
    if (info && fileName && !info.video) $("#add-name").value = fileName;
    if (info) $("#add-start").focus();
  }
}
$("#btn-add").onclick = () => openAdd();
$("#btn-add-empty").onclick = () => openAdd();
$("#add-cancel").onclick = () => dlgAdd.close();
$("#add-urls").addEventListener("input", () => {
  probed = null;
  addKind = null;
  addTitle = null;
  resetStream();
  $("#add-info").classList.add("hidden");
});

// ---------- streams (HLS, DASH) and videos on pages in the add dialog ----------
const isStreamUrl = (s) => /^https?:\/\/[^?#\s]+\.(m3u8|mpd)([?#].*)?$/i.test(s);
const fileSafe = (s) => String(s ?? "").replace(/[<>:"/\\|?*\u0000-\u001f]/g, "_").replace(/\s+/g, " ").trim();
function fmtLength(s) {
  s = Math.round(s || 0);
  if (!s) return "";
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), r = s % 60;
  return h ? `${h}:${String(m).padStart(2, "0")}:${String(r).padStart(2, "0")}` : `${m}:${String(r).padStart(2, "0")}`;
}
function resetStream() {
  streamInfo = null;
  videoInfo = null;
  $("#add-stream").classList.add("hidden");
  $("#add-video").classList.add("hidden");
  $("#add-info").classList.remove("stream", "video", "grabbed");
}
function showChoice() {
  const c = streamInfo?.choices[$("#add-quality").selectedIndex] ?? streamInfo?.choices[0];
  $("#add-audio-row").classList.toggle("hidden", !c?.audio);
  $("#add-audio-note").classList.toggle("hidden", !c?.audio);
  setText($("#add-audio-text"), c?.audio ? `Also save the sound (${c.audio}) as a second file` : "");
  setText($("#add-audio-note"), c?.audio
    ? "This stream keeps its sound apart from the picture. DownLite saves the sound as a second file next to the video. The two are not joined into one file, because that needs a program like ffmpeg, which DownLite does not include."
    : "");
}
$("#add-quality").addEventListener("change", showChoice);
/** The address is an HLS or DASH stream: list its qualities. */
async function checkStream(url) {
  streamInfo = await withLogin(async (login) => {
    const info = await api.inspectStream(url, addHeaders, login);
    addLogin = login;
    return info;
  }, addLogin);
  probed = { stream: streamInfo.kind };
  $("#add-quality").replaceChildren(...streamInfo.choices.map((c) => {
    const o = document.createElement("option");
    o.textContent = [c.label, c.size ? `about ${fmtBytes(c.size)}` : "", c.audio ? "sound as a second file" : ""].filter(Boolean).join(" · ");
    return o;
  }));
  $("#add-name").value = `${fileSafe(addTitle || streamInfo.title) || "video"}.${streamInfo.videoExt}`;
  $("#add-dir").value = streamInfo.suggestedDir;
  $("#add-meta").textContent =
    `${streamInfo.kind === "hls" ? "HLS" : "DASH"} stream${streamInfo.duration ? ` · ${fmtLength(streamInfo.duration)}` : ""} · ` +
    "downloaded in parts, so Stop and Resume lose almost nothing";
  $("#add-info").classList.add("stream");
  $("#add-stream").classList.remove("hidden");
  $("#add-info").classList.remove("hidden");
  showChoice();
  return probed;
}

async function checkLink() {
  const urls = urlsFromBox();
  addError("");
  if (urls.length !== 1) {
    addError(urls.length ? "Checking works on one address at a time. Several addresses are added directly" : "Paste an address first");
    return null;
  }
  if (isTorrentSource(urls[0])) {
    const dn = urls[0].startsWith("magnet:") ? new URLSearchParams(urls[0].split("?")[1] || "").get("dn") : null;
    probed = { torrent: true };
    $("#add-info").classList.remove("hidden");
    $("#add-info").classList.add("torrent");
    $("#add-meta").textContent = `Torrent${dn ? ` · ${dn}` : ""} · saved in the Torrents folder · the file list comes from other peers`;
    return probed;
  }
  $("#add-info").classList.remove("torrent");
  $("#add-check").disabled = true;
  $("#add-check").textContent = "Checking";
  try {
    if (addKind === "hls" || addKind === "dash" || isStreamUrl(urls[0])) return await checkStream(urls[0]);
    if (addKind === "page" || isVideoPage(urls[0])) return await checkVideo(urls[0]);
    probed = await withLogin(async (login) => {
      const info = await api.probe(urls[0], addHeaders, login);
      addLogin = login;
      return info;
    }, addLogin);
    if (probed.stream) return await checkStream(urls[0]);
    if (/^text\/html/i.test(probed.contentType || "")) {
      // a web page: when there is a video on it, that is what was meant
      const page = probed;
      try { return await checkVideo(urls[0]); } catch { probed = page; }
      // no video: the page of a file host, with the file behind its download
      // button, or a page that lists such pages
      try {
        const g = await api.grab(urls[0], addHeaders, true);
        if (g.file) probed = { ...g.file, grabbed: true };
        else if (g.links.length) probed = { ...page, links: g.links.length };
      } catch { /* it stays a page */ }
    }
    $("#add-name").value = probed.fileName;
    $("#add-dir").value = probed.suggestedDir;
    $("#add-meta").textContent = probed.links
      ? `Web page with ${probed.links} link${probed.links === 1 ? "" : "s"} that may lead to files · press Grab links to choose among them`
      : `${probed.totalSize != null ? fmtBytes(probed.totalSize) : "Unknown size"} · ` +
        `${probed.category} · ${probed.resumable ? "resumable, multiple connections" : "not resumable, one connection"}` +
        (probed.grabbed ? " · found behind the download button of the page" : "");
    $("#add-info").classList.toggle("grabbed", !!probed.grabbed);
    $("#add-info").classList.remove("hidden");
    return probed;
  } catch (e) {
    addError(String(e));
    return null;
  } finally {
    $("#add-check").disabled = false;
    $("#add-check").textContent = "Check address";
  }
}
$("#add-check").onclick = checkLink;

// Videos DownLite reads from a page itself: YouTube, and pages with a stream
// or a video file in them.
const isVideoPage = (s) => /^https?:\/\/(?:(?:www|m|music)\.)?(?:youtube\.com\/(?:watch\?|shorts\/|embed\/|live\/)|youtu\.be\/[\w-]{11}|youtube-nocookie\.com\/embed\/)/i.test(s);
const videoOptionText = (info, o) =>
  [o.label, o.detail, o.size ? (info.source === "youtube" || info.source === "file" ? "" : "about ") + fmtBytes(o.size) : ""].filter(Boolean).join(" · ");
function videoExt() {
  return videoInfo?.options[Math.max(0, $("#add-vquality").selectedIndex)]?.ext ?? "";
}
$("#add-vquality").addEventListener("change", () => {
  const ext = videoExt();
  if (ext) $("#add-name").value = $("#add-name").value.replace(/\.[A-Za-z0-9]{2,5}$/, "") + "." + ext;
});
/** The address is a video page: list the qualities of the video on it. */
async function checkVideo(url) {
  const info = await api.videoInfo(url, addHeaders, addKind, addTitle);
  resetStream();
  videoInfo = info;
  probed = { video: true };
  $("#add-vquality").replaceChildren(...info.options.map((o) => {
    const el = document.createElement("option");
    el.textContent = videoOptionText(info, o);
    return el;
  }));
  $("#add-name").value = `${fileSafe(info.title) || "video"}.${info.options[0].ext}`;
  $("#add-dir").value = info.suggestedDir;
  const what = info.source === "youtube" ? "YouTube" : info.source === "hls" ? "HLS stream" : info.source === "dash" ? "DASH stream" : "Video file";
  $("#add-meta").textContent = [info.page ? `${what} found on the page` : what, fmtLength(info.duration)].filter(Boolean).join(" · ");
  setText($("#add-vnote"), info.source === "youtube"
    ? "DownLite downloads the picture and the sound over several connections and joins them into one file. No other program is needed."
    : info.options.some((o) => o.detail === "sound as a second file")
      ? "This stream keeps its sound apart from the picture. DownLite saves the sound as a second file next to the video."
      : "");
  $("#add-info").classList.add("video");
  $("#add-video").classList.remove("hidden");
  $("#add-info").classList.remove("hidden");
  return probed;
}
/** A video page among a list of links: its best quality. */
async function addBestVideo(url, start) {
  const info = await api.videoInfo(url, addHeaders, null, null);
  return api.addVideo({ source: info.source, url: info.url, page: info.page, headers: addHeaders ?? [], option: info.options[0].id, fileName: null, saveDir: null, start });
}
/** A list of links with stream addresses among them: each stream in its best quality, with its sound. */
async function addBestStream(url, start) {
  const info = await api.inspectStream(url, addHeaders, null);
  return api.addStream({ url, headers: addHeaders ?? [], choice: 0, withAudio: true, fileName: fileSafe(addTitle || info.title) || null, saveDir: null, start, login: null });
}

// .torrent files: from the button in Add download, or dropped on the window
async function addTorrentFiles(files) {
  let added = 0;
  for (const f of files) {
    try {
      const buf = new Uint8Array(await f.arrayBuffer());
      state.selected = await api.addTorrentFile(Array.from(buf), true);
      added++;
    } catch (e) { toast(`${f.name}: ${e}`); }
  }
  if (added) { toast(`${added} torrent${added === 1 ? "" : "s"} added`); await refresh(); }
  return added;
}
$("#add-torrent-file").onclick = () => $("#add-file").click();
$("#add-file").onchange = async (e) => {
  const files = [...e.target.files];
  e.target.value = "";
  if (files.length && (await addTorrentFiles(files))) dlgAdd.close();
};
// "Import from file": a text file with a link on every line
$("#add-import").onclick = () => $("#add-import-file").click();
const MAX_LIST_FILE = 8 * 1024 * 1024;
async function linksFromFiles(files) {
  const links = [];
  for (const f of files) {
    if (f.size > MAX_LIST_FILE) { toast(`${f.name} is too large for a list of links`); continue; }
    try { links.push(...extractLinks(await f.text())); } catch (e) { toast(`${f.name}: ${e}`); }
  }
  return [...new Set(links)];
}
$("#add-import-file").onchange = async (e) => {
  const files = [...e.target.files];
  e.target.value = "";
  if (!files.length) return;
  const links = await linksFromFiles(files);
  const name = files.length === 1 ? files[0].name : `${files.length} files`;
  addLinks(links, links.length ? `${links.length} link${links.length === 1 ? "" : "s"} from ${name}` : null);
  if (!links.length) toast(`No links found in ${name}`);
};
async function addTorrentPaths(paths) {
  let added = 0;
  for (const p of paths) {
    try { state.selected = await api.addTorrent(p, true); added++; } catch (e) { toast(String(e)); }
  }
  if (added) { toast(`${added} torrent${added === 1 ? "" : "s"} added`); await refresh(); }
}
// Drops: a link or text dragged from a browser, a .txt list, .torrent files.
// (The window's own file-drop handler is off, see "dragDropEnabled" in
// tauri.conf.json: it would refuse everything that is not a file.)
const dropHint = document.createElement("div");
dropHint.className = "drop-hint hidden";
dropHint.textContent = "Drop links, a .txt list or .torrent files to add them";
document.body.append(dropHint);
let dragDepth = 0;
const canDrop = (dt) => !!dt && [...(dt.types || [])].some((t) => ["Files", "text/uri-list", "text/plain", "text/x-moz-url", "text/html"].includes(t));
// a dialog other than Add is open: leave the drop alone
const dropBlocked = () => !!document.querySelector("dialog[open]:not(#dlg-add)");
document.addEventListener("dragenter", (e) => {
  if (!canDrop(e.dataTransfer)) return;
  e.preventDefault();
  dragDepth++;
  if (!dropBlocked()) dropHint.classList.remove("hidden");
});
document.addEventListener("dragover", (e) => {
  if (!canDrop(e.dataTransfer)) return;
  e.preventDefault(); // without this the drop is refused and the file would open in the window
  e.dataTransfer.dropEffect = dropBlocked() ? "none" : "copy";
});
document.addEventListener("dragleave", () => {
  dragDepth = Math.max(0, dragDepth - 1);
  if (!dragDepth) dropHint.classList.add("hidden");
});
document.addEventListener("drop", async (e) => {
  dragDepth = 0;
  dropHint.classList.add("hidden");
  const dt = e.dataTransfer;
  if (!canDrop(dt)) return;
  e.preventDefault();
  if (dropBlocked()) return;
  const files = [...(dt.files || [])];
  const torrents = files.filter((f) => /\.torrent$/i.test(f.name));
  const lists = files.filter((f) => !/\.torrent$/i.test(f.name) && (f.type.startsWith("text/") || /\.(txt|text|lst|list|csv|url|md)$/i.test(f.name)));
  let links = await linksFromFiles(lists);
  if (!files.length) {
    // dragged text or link: the address list first, then the plain text, then the markup of a dragged link
    links = extractLinks([dt.getData("text/uri-list"), dt.getData("text/x-moz-url"), dt.getData("text/plain")].join("\n"));
    if (!links.length) {
      const hrefs = [...(dt.getData("text/html") || "").matchAll(/href=["']([^"']+)["']/gi)].map((m) => m[1]);
      links = extractLinks(hrefs.join("\n"));
    }
  }
  if (torrents.length) await addTorrentFiles(torrents);
  if (links.length) addLinks(links);
  else if (!torrents.length) toast(files.length ? "Nothing to add: drop links, a .txt list of links or .torrent files" : "No links found in what you dropped");
});

async function submitAdd(start) {
  const urls = urlsFromBox();
  if (!urls.length) return addError("Paste an address first");
  for (const b of ["#add-start", "#add-later"]) $(b).disabled = true;
  addError("");
  const failures = [];
  try {
    // A video page is never saved in place of its video: when the qualities
    // are not listed yet, list them first; when they cannot be, say why.
    if (urls.length === 1 && !videoInfo && !streamInfo && (addKind === "page" || isVideoPage(urls[0]))) {
      await checkVideo(urls[0]);
      return; // the qualities are listed now: the choice is the person's
    }
    if (urls.length === 1 && videoInfo) {
      const o = videoInfo.options[Math.max(0, $("#add-vquality").selectedIndex)];
      const made = await api.addVideo({
        source: videoInfo.source, url: videoInfo.url, page: videoInfo.page, headers: addHeaders ?? [],
        option: o.id, fileName: $("#add-name").value, saveDir: $("#add-dir").value, start,
      });
      state.selected = made[0].id;
      if (made.length > 1) toast("Saved as two files: the video, and its sound next to it");
    } else if (urls.length === 1 && streamInfo) {
      const withAudio = !$("#add-audio-row").classList.contains("hidden") && $("#add-audio").checked;
      const made = await withLogin((login) => api.addStream({
        url: urls[0], headers: addHeaders ?? [], choice: Math.max(0, $("#add-quality").selectedIndex),
        withAudio, fileName: $("#add-name").value, saveDir: $("#add-dir").value, start, login,
      }), addLogin);
      state.selected = made[0].id;
      if (made.length > 1) toast("Saved as two files: the video, and its sound next to it");
    } else if (urls.length === 1 && probed?.grabbed) {
      const made = await api.addGrabbed([{ ...probed, fileName: $("#add-name").value }], $("#add-dir").value, addHeaders ?? [], start);
      state.selected = made[0].id;
    } else if (urls.length === 1 && probed && !probed.torrent) {
      const hash = $("#add-hash").value.trim() || null;
      const d = await withLogin((login) => api.add(urls[0], $("#add-name").value, $("#add-dir").value, start, addHeaders, hash, login), addLogin);
      state.selected = d.id;
    } else {
      for (const u of urls) {
        if (isTorrentSource(u)) {
          try { state.selected = await api.addTorrent(u, start); } catch (e) { failures.push({ u, e }); }
          continue;
        }
        if (isStreamUrl(u)) {
          try { state.selected = (await addBestStream(u, start))[0].id; } catch (e) { failures.push({ u, e: String(e).split("\u001f")[0] }); }
          continue;
        }
        if (isVideoPage(u)) {
          try { state.selected = (await addBestVideo(u, start))[0].id; } catch (e) { failures.push({ u, e: String(e) }); }
          continue;
        }
        try {
          // the page of a file host: the file behind its download button
          let g = null;
          try { g = await api.grab(u, addHeaders, false); } catch { /* the plain way below says what is wrong */ }
          if (g?.file?.page) {
            state.selected = (await api.addGrabbed([g.file], null, addHeaders ?? [], start))[0].id;
            continue;
          }
          if (g && !g.file) throw "A web page with no download button DownLite can follow. Press Grab links to look for files it links to";
          // a login typed for one address is kept by the engine for the rest of that server's addresses
          const d = await withLogin((login) => api.add(u, null, null, start, addHeaders, null, login));
          state.selected = d.id;
        } catch (e) {
          failures.push({ u, e: String(e).split("\u001f")[0] });
        }
      }
    }
  } catch (e) {
    failures.push({ u: urls[0], e });
  } finally {
    for (const b of ["#add-start", "#add-later"]) $(b).disabled = false;
  }
  if (failures.length) {
    addError(failures.map(({ u, e }) => `${u}\n  → ${e}`).join("\n"));
    $("#add-urls").value = failures.map((f) => f.u).join("\n");
  } else {
    dlgAdd.close();
  }
  await refresh();
}
// ---------- link grabber ----------
// Page addresses go in, files come out: every address is opened, and the
// file behind its download button is listed with its name and size. A page
// that only lists other pages has those opened too. Nothing is added until
// the person has picked.
const Grab = (() => {
  const dlg = $("#dlg-grab"), list = $("#grab-list");
  const AT_ONCE = 4;
  let rows = [], headers = null, run = 0, busy = 0, next = 0;
  const host = (u) => { try { return new URL(u).host.replace(/^www\./, ""); } catch { return ""; } };
  const picked = () => rows.filter((r) => r.file && r.selected);
  function paint(r) {
    const el = r.el;
    el.className = `frow grab-row g-${r.file ? "file" : r.state}`;
    const box = el.querySelector("input");
    box.disabled = !r.file;
    box.checked = !!r.file && r.selected;
    setTitle(el, r.file ? `${r.file.fileName}\n${r.source}` : r.error ? `${r.source}\n${r.error}` : r.source);
    setHTML(el.querySelector(".fname"), r.file
      ? `${esc(r.file.fileName)} <span class="fdir">${esc(host(r.source))}</span>`
      : esc(r.source));
    setText(el.querySelector(".gstate"), r.file
      ? (r.file.totalSize != null ? fmtBytes(r.file.totalSize) : "Unknown size")
      : { wait: "Waiting", checking: "Checking", none: "No file found", page: `Page with ${r.count} link${r.count === 1 ? "" : "s"}`, error: r.error }[r.state]);
  }
  function add(source, depth) {
    if (rows.some((r) => r.source === source)) return;
    const el = document.createElement("label");
    el.setAttribute("role", "listitem");
    el.innerHTML = `<input type="checkbox" /><span class="fname"></span><span class="mono gstate"></span>`;
    const r = { source, depth, state: "wait", selected: true, el };
    el.querySelector("input").addEventListener("change", (e) => { r.selected = e.target.checked; summary(); });
    rows.push(r);
    list.append(el);
    paint(r);
  }
  function summary() {
    const files = rows.filter((r) => r.file), sel = picked();
    const left = rows.filter((r) => r.state === "wait" || r.state === "checking").length;
    const size = sel.reduce((n, r) => n + (r.file.totalSize || 0), 0);
    setText($("#grab-sum"), [
      files.length ? `${sel.length} of ${files.length} file${files.length === 1 ? "" : "s"}` : left ? "" : "No files found",
      size ? fmtBytes(size) : "",
      left ? `checking ${left} more` : "",
    ].filter(Boolean).join(" · "));
    const all = $("#grab-all");
    all.disabled = !files.length;
    all.checked = !!files.length && sel.length === files.length;
    all.indeterminate = sel.length > 0 && sel.length < files.length;
    for (const b of ["#grab-start", "#grab-later"]) $(b).disabled = !sel.length;
  }
  async function check(r, mine) {
    r.state = "checking";
    paint(r);
    try {
      const g = await api.grab(r.source, headers, r.depth === 0);
      if (mine !== run) return;
      if (g.file) {
        r.file = g.file;
        r.state = "file";
      } else if (g.links.length) {
        r.state = "page";
        r.count = g.links.length;
        for (const l of g.links) add(l, r.depth + 1);
      } else r.state = "none";
    } catch (e) {
      if (mine !== run) return;
      r.state = "error";
      r.error = String(e).split("\u001f")[0];
    }
    paint(r);
  }
  // a few addresses at a time, in the order of the list
  function pump(mine) {
    while (mine === run && busy < AT_ONCE && next < rows.length) {
      const r = rows[next++];
      busy++;
      check(r, mine).finally(() => {
        if (mine !== run) return;
        busy--;
        summary();
        pump(mine);
      });
    }
    summary();
  }
  function open(urls, hdrs = null) {
    run++;
    rows = [];
    headers = hdrs;
    busy = 0;
    next = 0;
    list.replaceChildren();
    $("#grab-dir").value = "";
    showError("");
    setText($("#grab-sub"), "DownLite opens every address and lists the file behind its download button. Pick the files you want.");
    for (const u of urls) add(u, 0);
    if (!dlg.open) dlg.showModal();
    pump(run);
  }
  function showError(msg) {
    $("#grab-error").textContent = msg || "";
    $("#grab-error").classList.toggle("hidden", !msg);
  }
  async function submit(start) {
    const files = picked().map((r) => r.file);
    if (!files.length) return;
    for (const b of ["#grab-start", "#grab-later"]) $(b).disabled = true;
    try {
      const made = await api.addGrabbed(files, $("#grab-dir").value.trim() || null, headers ?? [], start);
      if (made.length) state.selected = made[0].id;
      dlg.close();
      toast(`${made.length} download${made.length === 1 ? "" : "s"} ${start ? "added" : "added, stopped"}`);
      await refresh();
    } catch (e) {
      showError(String(e));
      summary();
    }
  }
  $("#grab-all").addEventListener("change", (e) => {
    for (const r of rows) if (r.file) { r.selected = e.target.checked; paint(r); }
    summary();
  });
  $("#grab-cancel").onclick = () => dlg.close();
  dlg.addEventListener("close", () => { run++; }); // answers still on their way are dropped
  $("#grab-start").onclick = () => submit(true);
  $("#grab-later").onclick = () => submit(false);
  return { open };
})();
$("#add-grab").onclick = () => {
  const urls = [...new Set(urlsFromBox().filter((u) => /^https?:\/\//i.test(u) && !isTorrentSource(u)))];
  if (!urls.length) return addError("Paste the addresses of the pages first, one per line");
  const hdrs = addHeaders;
  dlgAdd.close();
  Grab.open(urls, hdrs);
};
// A list of addresses was copied somewhere in Windows.
listen("external:grab", (e) => {
  if (document.querySelector("dialog[open]")) return;
  Grab.open(e.payload);
});

$("#add-start").onclick = () => submitAdd(true);
$("#add-later").onclick = () => submitAdd(false);

// ---------- change address ----------
const dlgUrl = $("#dlg-url");
let urlTarget = null;
function openUrlDialog(d) {
  urlTarget = d.id;
  $("#url-new").value = d.url;
  $("#url-error").classList.add("hidden");
  dlgUrl.showModal();
  $("#url-new").select();
}
$("#url-cancel").onclick = () => dlgUrl.close();
$("#url-ok").onclick = async () => {
  $("#url-ok").disabled = true;
  try {
    await api.updateUrl(urlTarget, $("#url-new").value.trim());
    dlgUrl.close();
    toast("Address saved, press Resume to continue");
  } catch (e) {
    $("#url-error").textContent = String(e);
    $("#url-error").classList.remove("hidden");
  } finally {
    $("#url-ok").disabled = false;
  }
};

// ---------- delete ----------
const dlgDel = $("#dlg-delete");
let delTarget = null;
let delTorrentPartial = false;
function openDelete(d) {
  delTarget = d.id;
  delTorrentPartial = isTorrent(d) && d.status !== "completed" && !isPending(d);
  $("#del-text").textContent = d.status === "completed"
    ? `Remove "${d.fileName}" from the list?`
    : `Remove "${d.fileName}" from the list? The partly downloaded data is deleted too`;
  $("#del-file").checked = false;
  $("#del-file-row").classList.toggle("hidden", d.status !== "completed");
  dlgDel.showModal();
}
$("#del-cancel").onclick = () => dlgDel.close();
$("#del-ok").onclick = async () => {
  dlgDel.close();
  await guard(api.remove(delTarget, $("#del-file").checked || delTorrentPartial));
  if (state.selected === delTarget) state.selected = null;
  await refresh();
};

// ---------- when everything finishes ----------
// One shot: exit, sleep or shut down when every download and torrent has
// finished. The engine keeps the choice (not saved, so a restart clears it).
const WHEN_DONE = {
  none: "When done",
  exit: "Exit when done",
  sleep: "Sleep when done",
  shutdown: "Shut down when done",
};
const WhenDone = (() => {
  const self = { action: "none" };
  const menu = $("#donemenu");
  const btn = $("#btn-whendone");
  const setOpen = (open) => {
    menu.classList.toggle("hidden", !open);
    btn.setAttribute("aria-expanded", String(open));
  };
  function paint() {
    btn.classList.toggle("armed", self.action !== "none");
    setText($("#whendone-label"), WHEN_DONE[self.action] ?? WHEN_DONE.none);
    btn.title = self.action === "none" ? "What to do once everything has finished" : `${WHEN_DONE[self.action]}: once, when everything has finished. Click to change`;
    for (const b of menu.querySelectorAll("[data-action]")) b.setAttribute("aria-checked", String(b.dataset.action === self.action));
  }
  self.set = (action) => { self.action = WHEN_DONE[action] ? action : "none"; paint(); };
  self.sync = async () => { try { self.set(await api.getFinishAction()); } catch { /* not ready */ } };
  btn.onclick = (e) => { e.stopPropagation(); setOpen(menu.classList.contains("hidden")); };
  document.addEventListener("click", (e) => { if (!e.target.closest(".menu-wrap")) setOpen(false); });
  menu.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-action]");
    if (!b) return;
    setOpen(false);
    const action = b.dataset.action;
    if ((await guard(api.setFinishAction(action))) === undefined) return; // refused: guard() showed why
    self.set(action);
    if (action === "sleep") toast("The computer will go to sleep once everything has finished, after a 20 second warning");
    else if (action === "shutdown") toast("The computer will shut down once everything has finished, after a 60 second warning");
    else if (action === "exit") toast("DownLite will close once everything has finished");
    else toast("Nothing will happen when the downloads finish");
  });
  listen("finish:changed", (e) => self.set(e.payload));
  return self;
})();
// A sleep or shut down is counting down: say so, and offer to cancel it.
const Power = (() => {
  const self = { p: null };
  const bar = $("#power-banner");
  let timer = 0;
  function tick() {
    const left = Math.max(0, Math.ceil((self.p.at - Date.now()) / 1000));
    const what = self.p.action === "sleep" ? "Going to sleep" : "Shutting down";
    setText($("#power-text"), left > 0 ? `${what} in ${left} s` : `${what} now`);
  }
  self.set = (p) => {
    self.p = p;
    bar.classList.toggle("hidden", !p);
    clearInterval(timer);
    if (p) { tick(); timer = setInterval(tick, 500); }
  };
  self.sync = async () => { try { self.set(await api.powerPending()); } catch { /* not ready */ } };
  $("#power-cancel").onclick = async () => {
    await guard(api.cancelPower());
    self.set(null);
    toast("Cancelled");
  };
  listen("power:changed", (e) => self.set(e.payload));
  return self;
})();

// ---------- scheduler ----------
const dlgSched = $("#dlg-sched");
$("#btn-scheduler").onclick = async () => {
  const s = (state.settings = await guard(api.getSettings()));
  if (!s) return;
  const sc = s.schedule;
  $("#sc-enabled").checked = sc.enabled;
  $("#sc-start").value = sc.startTime;
  $("#sc-stop-enabled").checked = sc.stopEnabled;
  $("#sc-stop").value = sc.stopTime;
  $$("#sc-days input").forEach((c, i) => (c.checked = sc.days[i]));
  $("#sc-action").value = sc.onComplete;
  $("#sc-error").classList.add("hidden");
  dlgSched.showModal();
};
$("#sc-cancel").onclick = () => dlgSched.close();
$("#sc-save").onclick = async () => {
  const s = { ...state.settings };
  s.schedule = {
    enabled: $("#sc-enabled").checked,
    startTime: $("#sc-start").value || "02:00",
    stopEnabled: $("#sc-stop-enabled").checked,
    stopTime: $("#sc-stop").value || "07:00",
    days: $$("#sc-days input").map((c) => c.checked),
    onComplete: $("#sc-action").value,
  };
  try {
    state.settings = await api.saveSettings(s);
    renderScheduleBadge();
    dlgSched.close();
    toast(s.schedule.enabled ? `Scheduled for ${s.schedule.startTime}` : "Scheduler off");
  } catch (e) {
    $("#sc-error").textContent = String(e);
    $("#sc-error").classList.remove("hidden");
  }
};

// ---------- settings ----------
const dlgSet = $("#dlg-settings");
function fillSettings(s) {
  showLook(s.theme, s.accent);
  $("#s-dir").value = s.downloadDir;
  $("#s-cat").checked = s.categorize;
  $("#s-conns").value = s.connections;
  $("#s-active").value = s.maxActive;
  $("#s-limit").value = s.speedLimitKbps;
  $("#s-tray").checked = s.minimizeToTray;
  $("#s-notify").checked = s.notify;
  $("#s-confirm").checked = s.confirmBrowserDownloads;
  $("#s-resume").checked = s.resumeOnStart;
  $("#s-reconnect").checked = s.autoReconnect;
  $("#s-autostart").checked = s.startWithWindows;
  $("#s-clip").checked = s.monitorClipboard;
  $("#s-seed").value = s.seedTorrents ? "seed" : "stop";
  $("#s-uplimit").value = s.uploadLimitKbps;
  $("#s-ratio").value = s.seedRatio;
  $("#s-magnets").checked = s.handleMagnets;
  renderMagnetState();
  fillCategories(s);
  fillBandwidth(s);
  fillProxy(s);
  renderTorrentDir();
  $("#s-error").classList.add("hidden");
}
$("#btn-settings").onclick = async () => {
  const s = (state.settings = await guard(api.getSettings()));
  if (!s) return;
  fillSettings(s);
  backupResult("");
  showSection(openSection);
  openSection = "general";
  dlgSet.showModal();
};
// ---------- settings: export and import ----------
function backupResult(text, bad = false) {
  const el = $("#b-result");
  el.textContent = text;
  el.classList.toggle("hidden", !text);
  el.classList.toggle("bad", bad);
}
const plural = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;
async function exportBackup(path) {
  try {
    const msg = await api.exportData(path);
    backupResult(`${msg}\n${path}`);
    toast("Exported");
  } catch (e) { backupResult(String(e), true); }
}
async function importBackup(path) {
  try {
    const r = await api.importData(path);
    // the settings, categories, theme and lists may all have changed
    state.settings = await api.getSettings();
    fillSettings(state.settings);
    applyLook(state.settings.theme, state.settings.accent);
    applyCategories();
    await refresh();
    const lines = [
      `Downloads: ${r.downloadsAdded} added, ${r.downloadsSkipped} skipped (already in the list)`,
      r.torrentsAdded || r.torrentsSkipped ? `Torrents: ${r.torrentsAdded} added, ${r.torrentsSkipped} skipped` : "",
      r.settingsApplied ? "Settings applied" : "",
      ...r.problems,
    ].filter(Boolean);
    backupResult(lines.join("\n"), r.problems.length > 0 && !r.settingsApplied && !r.downloadsAdded);
    toast(`Imported ${plural(r.downloadsAdded + r.torrentsAdded, "download")}${r.settingsApplied ? " and the settings" : ""}`);
  } catch (e) { backupResult(String(e), true); }
}
// the native Windows dialogs; cancelling returns null
$("#b-export").onclick = async () => {
  const path = await guard(api.pickBackup(true));
  if (path) await exportBackup(path);
};
$("#b-import").onclick = async () => {
  const path = await guard(api.pickBackup(false));
  if (path) await importBackup(path);
};

// ---------- settings: theme and accent ----------
// Choosing previews at once; Save keeps it, closing any other way goes back.
let look = { theme: "system", accent: "amber" };
function showLook(theme, accent) {
  look = { theme, accent };
  for (const b of $$("#s-theme button")) b.setAttribute("aria-checked", String(b.dataset.value === theme));
  for (const b of $$("#s-accent button")) b.setAttribute("aria-checked", String(b.dataset.accent === accent));
}
function applyLook(theme, accent) {
  Theme.apply(theme, accent);
  Flow.draw(); // the chart reads the theme's greys when it draws
}
$("#s-theme").addEventListener("click", (e) => {
  const b = e.target.closest("button");
  if (!b) return;
  showLook(b.dataset.value, look.accent);
  applyLook(look.theme, look.accent);
});
$("#s-accent").addEventListener("click", (e) => {
  const b = e.target.closest("button");
  if (!b) return;
  showLook(look.theme, b.dataset.accent);
  applyLook(look.theme, look.accent);
});
dlgSet.addEventListener("close", () => {
  const s = state.settings;
  if (s) applyLook(s.theme, s.accent);
});

// ---------- settings: proxy and saved logins ----------
const PROXY_NOTES = {
  none: "Downloads go straight out, whatever Windows is set to.",
  system: "Uses the proxy Windows is set to use (Settings, Network and internet, Proxy). If it has none, downloads go straight out.",
  manual: "Uses the proxy below for every download, address check and update check.",
};
let proxyMode = "system";
function showProxyMode(mode) {
  proxyMode = mode;
  for (const b of $$("#px-mode button")) b.setAttribute("aria-checked", String(b.dataset.value === mode));
  $("#px-manual").classList.toggle("hidden", mode !== "manual");
  setText($("#px-note"), PROXY_NOTES[mode] ?? "");
}
$("#px-mode").addEventListener("click", (e) => {
  const b = e.target.closest("button");
  if (b) showProxyMode(b.dataset.value);
});
function fillProxy(s) {
  const p = s.proxy ?? {};
  showProxyMode(p.mode || "system");
  $("#px-kind").value = p.kind || "http";
  $("#px-host").value = p.host || "";
  $("#px-port").value = p.port || "";
  $("#px-user").value = p.username || "";
  $("#px-pass").value = "";
  $("#px-pass").placeholder = p.passwordSet ? "Saved. Type to change it" : "";
  setText($("#px-pass-note"), p.passwordSet
    ? "The password is stored encrypted by Windows. Clear the user name to forget it."
    : "The password is stored encrypted by Windows, never in the settings file.");
}
function collectProxy() {
  return {
    mode: proxyMode,
    kind: $("#px-kind").value,
    host: $("#px-host").value.trim(),
    port: Math.max(0, Math.min(65535, Math.floor(Number($("#px-port").value) || 0))),
    username: $("#px-user").value.trim(),
    password: $("#px-pass").value, // empty keeps the saved one
  };
}
async function renderLogins() {
  const list = (await guard(api.listLogins())) ?? [];
  const box = $("#logins");
  box.replaceChildren(...list.map((l) => {
    const row = document.createElement("div");
    row.className = "login-row";
    row.innerHTML = `<span class="mono"></span><span class="who"></span><button type="button" class="btn ghost small-btn" title="Forget this login">${icon("trash")}Forget</button>`;
    row.querySelector(".mono").textContent = l.host;
    row.querySelector(".mono").title = l.host;
    row.querySelector(".who").textContent = l.user;
    row.querySelector("button").onclick = async () => {
      await guard(api.forgetLogin(l.host));
      toast(`Forgot the login for ${l.host}`);
      renderLogins();
    };
    return row;
  }));
  $("#logins-empty").classList.toggle("hidden", list.length > 0);
}

// ---------- settings: speed schedule ----------
const bwRules = $("#bw-rules");
const DAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
function bwCard(r, fresh = false) {
  const el = document.createElement("div");
  el.className = `cat-card bw-rule${fresh ? " enter" : ""}`;
  el.innerHTML = `
    <div class="bw-line">
      <label>From <input class="bw-start" type="time" /></label>
      <label>To <input class="bw-end" type="time" /></label>
      <label>Limit, KB/s <input class="bw-limit" type="number" min="0" placeholder="0 = unlimited" /></label>
      <button type="button" class="btn ghost icon-only bw-del" title="Remove this time range" aria-label="Remove this time range">${icon("trash")}</button>
    </div>
    <div class="days">${DAYS.map((d) => `<label><input type="checkbox" />${d}</label>`).join("")}</div>`;
  el.querySelector(".bw-start").value = r.start;
  el.querySelector(".bw-end").value = r.end;
  el.querySelector(".bw-limit").value = r.limitKbps || "";
  el.querySelectorAll(".days input").forEach((c, i) => (c.checked = !!r.days[i]));
  return el;
}
function fillBandwidth(s) {
  const b = s.bandwidth ?? { enabled: false, rules: [] };
  $("#bw-enabled").checked = b.enabled;
  $("#bw-body").classList.toggle("hidden", !b.enabled);
  bwRules.replaceChildren(...b.rules.map((r) => bwCard(r)));
}
function collectBandwidth() {
  return {
    enabled: $("#bw-enabled").checked,
    rules: [...bwRules.children].map((card) => ({
      days: [...card.querySelectorAll(".days input")].map((c) => c.checked),
      start: card.querySelector(".bw-start").value || "00:00",
      end: card.querySelector(".bw-end").value || "07:00",
      limitKbps: Math.max(0, Math.floor(Number(card.querySelector(".bw-limit").value) || 0)),
    })),
  };
}
$("#bw-enabled").addEventListener("change", () => {
  const on = $("#bw-enabled").checked;
  $("#bw-body").classList.toggle("hidden", !on);
  if (on && !bwRules.children.length) bwRules.append(bwCard({ days: Array(7).fill(true), start: "00:00", end: "07:00", limitKbps: 0 }, true));
});
$("#bw-add").onclick = () => {
  const card = bwCard({ days: Array(7).fill(true), start: "00:00", end: "07:00", limitKbps: 0 }, true);
  bwRules.append(card);
  card.scrollIntoView({ block: "nearest", behavior: "smooth" });
};
bwRules.addEventListener("click", (e) => {
  const card = e.target.closest(".bw-rule");
  if (!card || !e.target.closest(".bw-del")) return;
  card.classList.add("leaving");
  setTimeout(() => card.remove(), 160);
});

// ---------- settings: categories ----------
const CAT_ICONS = [
  ["tag", "Tag"],
  ["package", "Package"],
  ["doc", "Document"],
  ["music", "Music"],
  ["app", "Program"],
  ["film", "Film"],
  ["file", "File"],
  ["folder", "Folder"],
  ["cat-image", "Image"],
  ["cat-camera", "Camera"],
  ["cat-video", "Video camera"],
  ["cat-clapper", "Clapperboard"],
  ["cat-play-circle", "Play"],
  ["cat-tv", "TV"],
  ["cat-monitor", "Monitor"],
  ["cat-laptop", "Laptop"],
  ["cat-smartphone", "Smartphone"],
  ["cat-tablet", "Tablet"],
  ["cat-gamepad", "Game controller"],
  ["cat-joystick", "Joystick"],
  ["cat-headphones", "Headphones"],
  ["cat-mic", "Microphone"],
  ["cat-radio", "Radio"],
  ["cat-podcast", "Podcast"],
  ["cat-music-note", "Music note"],
  ["cat-volume", "Speaker"],
  ["cat-book", "Book"],
  ["cat-book-open", "Open book"],
  ["cat-notebook", "Notebook"],
  ["cat-newspaper", "Newspaper"],
  ["cat-clipboard", "Clipboard"],
  ["cat-file-code", "Code file"],
  ["cat-file-sheet", "Spreadsheet"],
  ["cat-file-chart", "Presentation"],
  ["cat-file-archive", "Archive file"],
  ["cat-file-image", "Image file"],
  ["cat-file-audio", "Audio file"],
  ["cat-file-video", "Video file"],
  ["cat-file-lock", "Locked file"],
  ["cat-file-check", "Verified file"],
  ["cat-code", "Code"],
  ["cat-terminal", "Terminal"],
  ["cat-database", "Database"],
  ["cat-server", "Server"],
  ["cat-cloud", "Cloud"],
  ["cat-hard-drive", "Hard drive"],
  ["cat-disc", "Disc"],
  ["cat-usb", "USB"],
  ["cat-cpu", "Processor"],
  ["cat-wifi", "Wi-Fi"],
  ["cat-printer", "Printer"],
  ["cat-lock", "Lock"],
  ["cat-shield", "Shield"],
  ["cat-mail", "Mail"],
  ["cat-message", "Message"],
  ["cat-bell", "Bell"],
  ["cat-calendar", "Calendar"],
  ["cat-star", "Star"],
  ["cat-heart", "Heart"],
  ["cat-bookmark", "Bookmark"],
  ["cat-flag", "Flag"],
  ["cat-pin", "Pin"],
  ["cat-eye", "Eye"],
  ["cat-home", "Home"],
  ["cat-briefcase", "Briefcase"],
  ["cat-shopping-bag", "Shopping bag"],
  ["cat-cart", "Cart"],
  ["cat-gift", "Gift"],
  ["cat-wallet", "Wallet"],
  ["cat-credit-card", "Credit card"],
  ["cat-dollar", "Dollar"],
  ["cat-chart-bar", "Chart"],
  ["cat-graduation-cap", "Graduation cap"],
  ["cat-palette", "Palette"],
  ["cat-brush", "Brush"],
  ["cat-pen", "Pen"],
  ["cat-scissors", "Scissors"],
  ["cat-wrench", "Wrench"],
  ["cat-hammer", "Hammer"],
  ["cat-cog", "Settings"],
  ["cat-lightbulb", "Idea"],
  ["cat-rocket", "Rocket"],
  ["cat-plane", "Plane"],
  ["cat-car", "Car"],
  ["cat-bike", "Bike"],
  ["cat-anchor", "Anchor"],
  ["cat-map", "Map"],
  ["cat-compass", "Compass"],
  ["cat-leaf", "Leaf"],
  ["cat-tree", "Tree"],
  ["cat-sun", "Sun"],
  ["cat-moon", "Moon"],
  ["cat-umbrella", "Umbrella"],
  ["cat-flame", "Flame"],
  ["cat-zap", "Lightning"],
  ["cat-coffee", "Coffee"],
  ["cat-utensils", "Food"],
  ["cat-dumbbell", "Fitness"],
  ["cat-layers", "Layers"],
  ["cat-box", "Box"],
  ["cat-archive", "Archive"],
  ["cat-folder-heart", "Favourite folder"],
  ["cat-folder-lock", "Locked folder"],
  ["cat-folder-down", "Folder down"],
  ["cat-users", "People"],
  ["cat-user", "Person"],
  ["cat-bug", "Bug"],
  ["cat-flask", "Science"],
  ["cat-atom", "Atom"],
  ["cat-target", "Target"],
  ["cat-award", "Award"],
  ["cat-trophy", "Trophy"],
  ["cat-crown", "Crown"],
  ["cat-sparkles", "Sparkles"],
  ["globe", "Globe"],
  ["link", "Link"],
  ["key", "Key"],
  ["clock", "Clock"],
  ["puzzle", "Puzzle"],
  ["inbox", "Inbox"],
  ["magnet", "Magnet"],
  ["download", "Download"],
  ["upload", "Upload"],
];
const catList = $("#cat-list");
const parseExts = (text) => [...new Set(text.split(/[\s,;]+/).map((x) => x.trim().replace(/^[*.]+/, "").toLowerCase()).filter(Boolean))];

function catCard(c, fresh = false) {
  const el = document.createElement("div");
  el.className = `cat-card${fresh ? " enter" : ""}`;
  el.dataset.icon = c.icon || "tag";
  el.innerHTML = `
    <div class="cat-head">
      <button type="button" class="cat-icon" title="Change the icon" aria-label="Change the icon" aria-expanded="false">${icon(el.dataset.icon)}</button>
      <input class="cat-name" type="text" maxlength="40" spellcheck="false" placeholder="Category name" aria-label="Category name" />
      <button type="button" class="btn ghost icon-only cat-del" title="Delete this category" aria-label="Delete this category">${icon("trash")}</button>
    </div>
    <div class="cat-icons hidden">
      <input class="cat-icon-filter" type="text" spellcheck="false" autocomplete="off" placeholder="Search icons" aria-label="Search icons" />
      <div class="cat-icon-grid">${CAT_ICONS.map(([n, label]) => `<button type="button" data-icon="${n}" data-label="${label.toLowerCase()}" title="${label}" aria-label="${label}">${icon(n)}</button>`).join("")}</div>
      <p class="cat-icon-none hidden">No icon matches.</p>
    </div>
    <div class="cat-fields">
      <label>File types <input class="cat-ext" type="text" spellcheck="false" placeholder="zip, rar, 7z" /></label>
      <label>Folder <span class="path-row"><input class="cat-folder" type="text" spellcheck="false" placeholder="Name or full path" /><button type="button" class="btn icon-only browse" data-browse title="Choose a folder" aria-label="Choose a folder">${icon("folder")}</button></span></label>
    </div>`;
  el.querySelector(".cat-name").value = c.name;
  el.querySelector(".cat-ext").value = c.extensions.join(", ");
  el.querySelector(".cat-folder").value = c.folder;
  // a new category's folder follows its name until the folder is typed
  if (fresh || c.folder === c.name) el.dataset.autoFolder = "1";
  markIcon(el);
  return el;
}
function markIcon(card) {
  for (const b of card.querySelectorAll(".cat-icons button")) b.classList.toggle("on", b.dataset.icon === card.dataset.icon);
}
function fillCategories(s) {
  catList.replaceChildren(...s.categories.map((c) => catCard(c)));
  $("#s-general-folder").value = s.generalFolder;
  $("#s-torrent-folder").value = s.torrentFolder;
  $("#cat-off").classList.toggle("hidden", s.categorize);
}
function collectCategories() {
  const out = [];
  for (const card of catList.children) {
    const c = {
      name: card.querySelector(".cat-name").value.trim(),
      extensions: parseExts(card.querySelector(".cat-ext").value),
      folder: card.querySelector(".cat-folder").value.trim(),
      icon: card.dataset.icon,
    };
    if (!c.name && !c.extensions.length && !c.folder) continue; // an empty card that was never filled in
    out.push(c);
  }
  return out;
}
catList.addEventListener("click", (e) => {
  const card = e.target.closest(".cat-card");
  if (!card) return;
  const pick = e.target.closest(".cat-icons button");
  if (pick) {
    card.dataset.icon = pick.dataset.icon;
    card.querySelector(".cat-icon > svg").innerHTML = iconInner(pick.dataset.icon);
    markIcon(card);
    return;
  }
  if (e.target.closest(".cat-icon")) {
    const panel = card.querySelector(".cat-icons");
    const open = panel.classList.toggle("hidden") === false;
    if (open) panel.querySelector(".cat-icon-filter").focus({ preventScroll: true });
    card.querySelector(".cat-icon").setAttribute("aria-expanded", String(open));
    return;
  }
  if (e.target.closest(".cat-del")) {
    card.classList.add("leaving");
    setTimeout(() => card.remove(), 160);
  }
});
catList.addEventListener("keydown", (e) => {
  if (e.target.matches(".cat-icon-filter") && e.key === "Enter") e.preventDefault();
});
catList.addEventListener("input", (e) => {
  const card = e.target.closest(".cat-card");
  if (!card) return;
  if (e.target.matches(".cat-icon-filter")) {
    const q = e.target.value.trim().toLowerCase();
    let shown = 0;
    for (const b of card.querySelectorAll(".cat-icon-grid button")) {
      const hit = !q || b.dataset.label.includes(q);
      b.classList.toggle("hidden", !hit);
      if (hit) shown++;
    }
    card.querySelector(".cat-icon-none").classList.toggle("hidden", shown > 0);
    return;
  }
  if (e.target.matches(".cat-name") && card.dataset.autoFolder) card.querySelector(".cat-folder").value = e.target.value;
  else if (e.target.matches(".cat-folder")) delete card.dataset.autoFolder;
});
// a file type belongs to one category: typing one that another category has moves it here
catList.addEventListener("change", (e) => {
  if (!e.target.matches(".cat-ext")) return;
  const mine = parseExts(e.target.value);
  e.target.value = mine.join(", ");
  const moved = [];
  for (const other of catList.querySelectorAll(".cat-ext")) {
    if (other === e.target) continue;
    const keep = parseExts(other.value).filter((x) => !mine.includes(x));
    if (keep.length !== parseExts(other.value).length) {
      const name = other.closest(".cat-card").querySelector(".cat-name").value.trim() || "another category";
      moved.push(...parseExts(other.value).filter((x) => mine.includes(x)).map((x) => `.${x} from ${name}`));
      other.value = keep.join(", ");
    }
  }
  if (moved.length) toast(`Moved ${moved.join(", ")}`);
});
$("#cat-add").onclick = () => {
  const card = catCard({ name: "", extensions: [], folder: "", icon: "tag" }, true);
  catList.append(card);
  card.scrollIntoView({ block: "nearest", behavior: "smooth" });
  card.querySelector(".cat-name").focus();
};
$("#cat-reset").onclick = async () => {
  const defs = await guard(invoke("default_categories"));
  if (!defs) return;
  fillCategories({ categories: defs, generalFolder: "", torrentFolder: "Torrents", categorize: $("#s-cat").checked });
  renderTorrentDir();
  toast("Default categories restored. Press Save to keep them");
};

let openSection = "general";
function showSection(name) {
  $$("#set-nav [data-sec]").forEach((a) => a.classList.toggle("active", a.dataset.sec === name));
  $$(".set-sec").forEach((sec) => sec.classList.toggle("hidden", sec.dataset.sec !== name));
  if (name === "extension") Ext.show();
  if (name === "network") renderLogins();
}
$$("#set-nav [data-sec]").forEach((a) => (a.onclick = () => showSection(a.dataset.sec)));
const isFullPath = (p) => /^[a-z]:[\\/]/i.test(p) || /^\\\\/.test(p);
function renderTorrentDir() {
  const dir = $("#s-dir").value.trim();
  const folder = $("#s-torrent-folder").value.trim();
  $("#s-tdir").textContent = !$("#s-cat").checked || !folder ? dir : isFullPath(folder) ? folder : `${dir}\\${folder}`;
}
$("#s-dir").addEventListener("input", renderTorrentDir);
$("#s-cat").addEventListener("change", () => { renderTorrentDir(); $("#cat-off").classList.toggle("hidden", $("#s-cat").checked); });
$("#s-torrent-folder").addEventListener("input", renderTorrentDir);
async function renderMagnetState() {
  const st = await guard(api.magnetStatus());
  if (!st) return;
  const other = st.otherMagnetApp || st.otherTorrentApp;
  let text;
  if (!$("#s-magnets").checked) text = "Magnet links open in whatever app Windows uses for them";
  else if (other) text = `Windows still sends them to another app you picked before (${other}). Open Windows default apps, find DownLite and choose it for MAGNET and .torrent`;
  else if (st.registered) text = "Clicking a magnet link in the browser opens it in DownLite. The browser may ask once whether to open DownLite";
  else text = "Press Save to make DownLite open magnet links";
  $("#s-magnet-state").textContent = text;
  $("#s-default-apps").classList.toggle("hidden", !other || !$("#s-magnets").checked);
}
$("#s-magnets").onchange = renderMagnetState;
$("#s-default-apps").onclick = () => guard(api.openDefaultApps());
$("#s-cancel").onclick = () => dlgSet.close();
$("#s-quit").onclick = () => api.quit();
$("#s-save").onclick = async () => {
  try {
    state.settings = await api.saveSettings({
      ...state.settings,
      downloadDir: $("#s-dir").value.trim(),
      categorize: $("#s-cat").checked,
      connections: Number($("#s-conns").value) || 8,
      maxActive: Number($("#s-active").value) || 3,
      speedLimitKbps: Math.max(0, Number($("#s-limit").value) || 0),
      minimizeToTray: $("#s-tray").checked,
      notify: $("#s-notify").checked,
      confirmBrowserDownloads: $("#s-confirm").checked,
      resumeOnStart: $("#s-resume").checked,
      autoReconnect: $("#s-reconnect").checked,
      startWithWindows: $("#s-autostart").checked,
      monitorClipboard: $("#s-clip").checked,
      seedTorrents: $("#s-seed").value === "seed",
      uploadLimitKbps: Math.max(0, Math.floor(Number($("#s-uplimit").value) || 0)),
      seedRatio: Math.max(0, Number($("#s-ratio").value) || 0),
      handleMagnets: $("#s-magnets").checked,
      theme: look.theme,
      accent: look.accent,
      categories: collectCategories(),
      bandwidth: collectBandwidth(),
      proxy: collectProxy(),
      generalFolder: $("#s-general-folder").value.trim(),
      torrentFolder: $("#s-torrent-folder").value.trim(),
    });
    applyCategories();
    dlgSet.close();
    toast("Settings saved");
  } catch (e) {
    $("#s-error").textContent = String(e);
    $("#s-error").classList.remove("hidden");
  }
};

// Every folder field has a folder button next to it: the Windows "Select
// folder" dialog, opened at what the field holds now. A plain name (a
// category folder) is read as a folder inside the download folder.
document.addEventListener("click", async (e) => {
  const btn = e.target.closest("[data-browse]");
  if (!btn) return;
  e.preventDefault();
  const input = btn.parentElement.querySelector("input");
  const base = $("#s-dir").value.trim() || state.settings?.downloadDir || "";
  const cur = input.value.trim();
  const isFull = /^([a-z]:[\\/]|\\\\)/i.test(cur);
  const start = isFull ? cur : cur && base ? `${base.replace(/[\\/]+$/, "")}\\${cur}` : base;
  const label = btn.closest("label")?.firstChild?.textContent?.trim().toLowerCase() || "";
  const title = label === "download folder" ? "Choose the download folder" : label === "save to" ? "Choose where to save it" : "Choose a folder";
  btn.disabled = true;
  try {
    const p = await guard(api.pickFolder(title, start));
    if (p) {
      input.value = p;
      input.dispatchEvent(new Event("input", { bubbles: true }));
      input.dispatchEvent(new Event("change", { bubbles: true }));
    }
  } finally { btn.disabled = false; }
});
// ---------- keyboard ----------
// Nothing of the browser engine underneath shows through: not its right-click
// menu (text fields keep theirs, for cut, copy and paste), and not what its
// keys open (reload, print, its find bar, its downloads list, caret browsing).
document.addEventListener("contextmenu", (e) => {
  if (!e.target.closest?.("input, textarea")) e.preventDefault();
});
document.addEventListener("keydown", (e) => {
  const k = e.key.toLowerCase();
  const ctrl = e.ctrlKey && !e.altKey;
  if (["f3", "f5", "f7", "f12"].includes(k) || (ctrl && ["r", "p", "g", "j", "u", "o", "s", "h"].includes(k)) || (ctrl && e.shiftKey && ["i", "j", "c", "delete"].includes(k))) {
    e.preventDefault();
  }
}, true);
document.addEventListener("keydown", (e) => {
  // Ctrl+F is ours, not the browser's find bar
  if (e.ctrlKey && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "f") {
    e.preventDefault();
    if (!document.querySelector("dialog[open]")) focusSearch();
    return;
  }
  if (document.querySelector("dialog[open]")) return;
  const d = selectedItem();
  const typing = !!e.target.closest?.("input, textarea, select");
  if (e.ctrlKey && e.key.toLowerCase() === "n") { e.preventDefault(); openAdd(); }
  else if (typing) return; // the search box has its own keys; the list's shortcuts stay out of its way
  else if (e.key === "Delete" && d) openDelete(d);
  else if (e.key === " " && d && canStop(d)) { e.preventDefault(); actions.stop(d); }
  else if (e.key === "Enter" && d) { if (canResume(d)) actions.resume(d); else if (d.status === "completed") actions.open(d); }
  else if (e.key === "Escape") { ctx.classList.add("hidden"); setAllMenu(false); }
  else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && !e.target.closest("input, textarea, select")) {
    const order = [...els.rows.children].map((x) => x.dataset.id);
    if (!order.length) return;
    e.preventDefault();
    const i = order.indexOf(state.selected);
    const next = i < 0 ? 0 : Math.max(0, Math.min(order.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)));
    state.selected = order[next];
    renderNow();
    rowEls.get(state.selected)?.scrollIntoView({ block: "nearest" });
  }
});
document.addEventListener("paste", (e) => {
  if (document.querySelector("dialog[open]")) return;
  if (e.target.closest?.("input, textarea")) return; // pasting into the search box is just text
  const text = e.clipboardData?.getData("text")?.trim();
  if (text && (/^https?:\/\//i.test(text) || /^magnet:\?/i.test(text))) openAdd({ url: text });
});

// ---------- data ----------
async function refresh() {
  [state.http, state.torrents] = await Promise.all([api.list(), api.listTorrents()]);
  Checksum.sync();
  if (!document.hidden) { WhenDone.sync(); Power.sync(); }
  mergeItems();
  Flow.sample(state.items);
  Files.check();
  render();
}
listen("downloads:update", (e) => {
  state.http = e.payload;
  mergeItems();
  Flow.sample(state.items);
  render();
});
listen("torrents:update", (e) => {
  state.torrents = e.payload;
  mergeItems();
  Flow.sample(state.items);
  Files.check();
  render();
});
Flow.attach($("#flow-canvas"));

// ---------- resizable bottom panel ----------
// The panel keeps its share of the window height, so it grows with a
// maximised window and shrinks with a small one. Drag to change the share,
// double-click to reset it.
(() => {
  const panel = $("#details");
  const handle = $("#details-resizer");
  const DEFAULT = 0.5;
  const KEY = "downlite.detailsShare";
  // leave room for the title bar, the list header and about three rows
  const clamp = (h) => Math.round(Math.max(200, Math.min(window.innerHeight - 240, h)));
  let share = DEFAULT;
  let chosen = false;
  try { const v = Number(localStorage.getItem(KEY)); if (v > 0.15 && v < 0.9) { share = v; chosen = true; } } catch {}
  const apply = () => {
    const h = share * window.innerHeight;
    panel.style.setProperty("--details-h", `${clamp(chosen ? h : Math.min(Math.max(h, 320), 600))}px`);
  };
  apply();

  handle.addEventListener("pointerdown", (e) => {
    e.preventDefault();
    handle.setPointerCapture(e.pointerId);
    handle.classList.add("dragging");
    document.body.classList.add("resizing");
    const startY = e.clientY;
    const startH = panel.getBoundingClientRect().height;
    const move = (ev) => {
      const h = clamp(startH + (startY - ev.clientY));
      share = h / window.innerHeight;
      chosen = true;
      panel.style.setProperty("--details-h", `${h}px`);
    };
    const up = () => {
      handle.removeEventListener("pointermove", move);
      handle.classList.remove("dragging");
      document.body.classList.remove("resizing");
      try { localStorage.setItem(KEY, share.toFixed(3)); } catch {}
    };
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", up, { once: true });
  });
  handle.addEventListener("dblclick", () => {
    share = DEFAULT;
    chosen = false;
    apply();
    try { localStorage.removeItem(KEY); } catch {}
  });
  let queued = false;
  window.addEventListener("resize", () => {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => { queued = false; apply(); });
  });
})();
listen("external:add", (e) => {
  const d = e.payload;
  // A .torrent file opened with the app: nothing to ask, add it.
  if (isTorrentPath(d.url)) { addTorrentPaths([d.url]); return; }
  const headers = [];
  if (d.cookies) headers.push(["Cookie", d.cookies]);
  if (d.referrer) headers.push(["Referer", d.referrer]);
  if (d.userAgent) headers.push(["User-Agent", d.userAgent]);
  openAdd({ url: d.url, headers, fileName: d.fileName, fromBrowser: true, kind: d.kind, title: d.title });
});
(async () => {
  state.settings = await guard(api.getSettings());
  renderScheduleBadge();
  if (state.settings) applyLook(state.settings.theme, state.settings.accent);
  applyCategories();
  await refresh();
  // magnet links / .torrent files the app was launched with
  const sources = (await guard(api.startupSources())) || [];
  const paths = sources.filter(isTorrentPath);
  if (paths.length) addTorrentPaths(paths);
  const links = sources.filter((s) => !isTorrentPath(s));
  if (links.length) openAdd({ url: links.join("\n") });
})();

// ---------- window controls (custom title bar) ----------
async function windowAction(action) {
  try {
    const max = await invoke("window_action", { action });
    $("#win-max").classList.toggle("is-max", max);
    $("#win-max").title = max ? "Restore" : "Maximize";
  } catch (e) {
    toast(`Window: ${e}`);
  }
}
$("#win-min").onclick = () => windowAction("minimize");
$("#win-max").onclick = () => windowAction("maximize");
$("#win-close").onclick = () => windowAction("close");
// ask for the maximised state once the resize settles, not on every pixel
let stateTimer = 0;
window.addEventListener("resize", () => { clearTimeout(stateTimer); stateTimer = setTimeout(() => windowAction("state"), 150); });
windowAction("state");

// ---------- updates (latest GitHub release) ----------
const updater = { info: null };
const dlgUp = $("#dlg-update");

function showUpdatePill(info) {
  updater.info = info;
  $("#btn-update").classList.toggle("hidden", !info?.available);
  if (info?.available) $("#update-label").textContent = `Update to ${info.latest}`;
}
async function checkForUpdates({ quiet }) {
  try {
    const info = await api.checkUpdate();
    showUpdatePill(info);
    return info;
  } catch (e) {
    if (!quiet) throw e;
    return null;
  }
}
function openUpdateDialog() {
  const info = updater.info;
  if (!info) return;
  $("#up-title").textContent = `Version ${info.latest} is available`;
  $("#up-sub").textContent = `You have ${info.current}. The app downloads the new version, swaps it in and restarts. Running downloads are stopped, resume them after the restart.`;
  $("#up-notes").textContent = info.notes.trim();
  $("#up-error").classList.add("hidden");
  $("#up-progress").classList.add("hidden");
  $("#up-install").disabled = !info.assetUrl;
  if (!info.assetUrl) {
    $("#up-error").textContent = "This release has no .exe attached. Download it from the release page.";
    $("#up-error").classList.remove("hidden");
  }
  dlgUp.showModal();
}
$("#btn-update").onclick = openUpdateDialog;
$("#up-cancel").onclick = () => dlgUp.close();
$("#up-page").onclick = () => updater.info && guard(invoke("open_release_page", { url: updater.info.pageUrl }));
$("#up-install").onclick = async () => {
  $("#up-install").disabled = true;
  $("#up-cancel").disabled = true;
  $("#up-progress").classList.remove("hidden");
  $("#up-error").classList.add("hidden");
  try {
    await api.installUpdate(); // the app exits and restarts on success
  } catch (e) {
    $("#up-error").textContent = String(e);
    $("#up-error").classList.remove("hidden");
    $("#up-install").disabled = false;
    $("#up-cancel").disabled = false;
  }
};
listen("update:progress", (e) => {
  const { done, total } = e.payload;
  $("#up-fill").style.transform = `scaleX(${total ? done / total : 0})`;
  $("#up-count").textContent = total ? `${fmtBytes(done)} / ${fmtBytes(total)}` : fmtBytes(done);
});

$("#s-check").onclick = async () => {
  $("#s-check").disabled = true;
  $("#s-update-state").textContent = "Checking";
  try {
    const info = await checkForUpdates({ quiet: false });
    if (info.available) {
      $("#s-update-state").textContent = `${info.latest} is available`;
      dlgSet.close();
      openUpdateDialog();
    } else {
      $("#s-update-state").textContent = "You have the latest version";
    }
  } catch (e) {
    $("#s-update-state").textContent = String(e);
  } finally {
    $("#s-check").disabled = false;
  }
};
api.version().then((v) => ($("#s-version").textContent = v));
// Check shortly after start, then every 6 hours.
setTimeout(() => checkForUpdates({ quiet: true }), 4000);
setInterval(() => checkForUpdates({ quiet: true }), 6 * 3600 * 1000);

// ---------- opening animation ----------
// The parts of the mark animate in CSS (styles.css, "opening animation"); here
// the name is split into letters, then the built mark flies onto the small
// one in the title bar (FLIP) and the app rises in behind it.
(() => {
  const splash = $("#splash");
  const body = document.body;
  const brand = $("#brand-mark");
  const finish = () => {
    body.classList.remove("booting", "entering");
    splash.remove();
  };
  if (matchMedia("(prefers-reduced-motion: reduce)").matches) return finish();
  const word = $("#splash-word");
  word.innerHTML = [...word.textContent].map((ch, i) =>
    `<span style="animation-delay:${560 + i * 30}ms">${esc(ch)}</span>`).join("");
  const safety = setTimeout(finish, 4000); // never leave the app hidden

  setTimeout(() => {
    const mark = $("#splash-mark");
    const from = mark.getBoundingClientRect();
    const to = brand.getBoundingClientRect();
    splash.classList.add("leaving");
    mark.style.transform = `translate(${to.left - from.left}px, ${to.top - from.top}px) scale(${to.width / from.width})`;
    setTimeout(() => {
      // the mark has landed: the title-bar copy takes over and settles
      body.classList.remove("booting");
      body.classList.add("entering");
      brand.classList.add("settle");
      splash.classList.add("done");
    }, 440);
    setTimeout(() => {
      clearTimeout(safety);
      splash.remove();
      body.classList.remove("entering");
      brand.classList.remove("settle");
    }, 1000);
  }, 1150);
})();

// ---------- settings → browser extension: status and step-by-step tour ----------
const Ext = (() => {
  let info = null;
  let step = 0;
  const BROWSER = { chrome: "Chrome", edge: "Edge", brave: "Brave" };
  const PAGE = { chrome: "chrome://extensions", edge: "edge://extensions", brave: "brave://extensions" };

  // Small drawn mock-ups of each screen (no image files).
  const bar = (addr, hl = false) =>
    `<div class="mock-bar"><i></i><i></i><i></i><span class="mock-addr${hl ? " hl" : ""}">${addr}</span></div>`;
  const cursor = (x, y) => `<span class="mock-cursor" style="left:${x};top:${y}"></span>`;
  const mark = `<span class="mock-ico">${logoHTML()}</span>`;
  const extHeader = (devOn, devHl) => `
    <div class="mock-row"><span class="mock-title">Extensions</span><span class="grow"></span>
      <span class="mock-muted">Developer mode</span><span class="mock-toggle${devOn ? " on" : ""}${devHl ? " hl" : ""}"></span></div>`;

  const SHOTS = [
    // 1. the folder the files are saved to
    () => `<div class="mock">${bar("This PC › Documents")}
      <div class="mock-body">
        <div class="mock-file"><span class="fi"></span>Downloads</div>
        <div class="mock-file sel hl"><span class="fi"></span>DownLite Extension</div>
        <div class="mock-file"><span class="fi"></span>Projects</div>
        <div class="mock-row mock-muted" style="margin-top:auto">manifest.json · background.js · popup.html · icons</div>
      </div></div>`,
    // 2. the extensions page
    () => `<div class="mock">${bar("chrome://extensions", true)}
      <div class="mock-body">${extHeader(false, false)}
        <div class="mock-card"><div class="mock-line" style="width:60%"></div><div class="mock-line" style="width:85%"></div></div>
        <div class="mock-card"><div class="mock-line" style="width:45%"></div><div class="mock-line" style="width:70%"></div></div>
        ${cursor("46%", "14px")}
      </div></div>`,
    // 3. developer mode on
    () => `<div class="mock">${bar("chrome://extensions")}
      <div class="mock-body">${extHeader(true, true)}
        <div class="mock-card"><div class="mock-line" style="width:60%"></div><div class="mock-line" style="width:85%"></div></div>
        ${cursor("90%", "30px")}
      </div></div>`,
    // 4. load unpacked + folder picker
    () => `<div class="mock">${bar("chrome://extensions")}
      <div class="mock-body">${extHeader(true, false)}
        <div class="mock-row"><span class="mock-pill hl">Load unpacked</span><span class="mock-pill">Pack extension</span><span class="mock-pill">Update</span></div>
        <div class="mock-card" style="position:absolute;left:28%;right:6%;top:82px">
          <span class="mock-muted">Select the extension directory</span>
          <div class="mock-file sel"><span class="fi"></span>DownLite Extension</div>
          <div class="mock-row"><span class="grow"></span><span class="mock-btn">Select Folder</span></div>
        </div>
        ${cursor("20%", "62px")}
      </div></div>`,
    // 5. installed, popup says connected
    () => `<div class="mock">${bar("chrome://extensions")}
      <div class="mock-body">${extHeader(true, false)}
        <div class="mock-card hl"><div class="mock-row">${mark}<strong>DownLite Integration</strong>
          <span class="mock-muted">${esc(info?.bundledVersion || "")}</span><span class="grow"></span><span class="mock-toggle on"></span></div>
          <span class="mock-muted">Send browser downloads to the DownLite download manager.</span></div>
        <div class="mock-popup"><div class="mock-row">${mark}<strong>DownLite</strong></div>
          <span class="ok">● Connected to DownLite</span><div class="mock-line" style="width:80%"></div></div>
      </div></div>`,
  ];

  function browsersButtons() {
    const list = info?.browsers?.length ? info.browsers : [];
    const btns = list.map((b) => `<button type="button" class="btn" data-open="${b}">Open in ${BROWSER[b]}</button>`).join("");
    const first = list[0] || "chrome";
    return `${btns}<button type="button" class="btn ghost" data-copy="${PAGE[first]}">${icon("copy")}Copy ${PAGE[first]}</button>`;
  }

  const STEPS = [
    {
      title: "Save the extension files",
      body: "The extension comes with DownLite. Save it to a folder on this PC. The browser loads it from there, so leave the folder where it is.",
      actions: () => `<button type="button" class="btn primary" data-act="save">${icon("download")}${info?.saved ? "Save again" : "Save extension files"}</button>
        ${info?.saved ? `<button type="button" class="btn ghost" data-act="folder">${icon("folder")}Show folder</button><span class="path mono">${esc(info.folder)}</span>` : ""}`,
    },
    {
      title: "Open the extensions page",
      body: "Open the extensions page of Chrome, Edge or Brave. The buttons open it for you. You can also type the address in the browser yourself.",
      actions: browsersButtons,
    },
    {
      title: "Turn on Developer mode",
      body: "Switch on Developer mode. In Chrome and Brave it is in the top right corner. In Edge it is in the menu on the left.",
      actions: () => "",
    },
    {
      title: "Load unpacked, pick the folder",
      body: "Click Load unpacked, open the DownLite Extension folder and click Select Folder. Tip: paste the path below into the picker's address bar.",
      actions: () => `<button type="button" class="btn" data-copy-path="1">${icon("copy")}Copy folder path</button><span class="path mono">${esc(info?.folder || "")}</span>`,
    },
    {
      title: "Pin it and check",
      body: "Click the puzzle piece next to the address bar and pin DownLite. Its popup should say Connected to DownLite. Downloads you start in the browser now come here.",
      actions: () => `<button type="button" class="btn" data-act="check">${icon("restart")}Check connection</button>`,
    },
  ];

  function renderStatus() {
    const box = $("#ext-status");
    box.classList.remove("on", "old");
    const seen = info?.lastSeen ? Math.max(0, Date.now() - info.lastSeen) : null;
    const outdated = info?.saved && info.savedVersion !== info.bundledVersion;
    if (seen != null) {
      box.classList.add("on");
      const mins = Math.round(seen / 60000);
      $("#ext-state").textContent = "Connected";
      $("#ext-sub").textContent = mins < 1 ? "The extension talked to DownLite just now" : `Last heard from ${fmtTime(Math.round(seen / 1000))} ago`;
    } else if (outdated) {
      box.classList.add("old");
      $("#ext-state").textContent = `Version ${info.bundledVersion} is ready`;
      $("#ext-sub").textContent = `The saved files are ${info.savedVersion}. Save them again (step 1), then click the reload arrow on the extension in the browser.`;
    } else if (info?.saved) {
      box.classList.add("old");
      $("#ext-state").textContent = "Files saved, not connected yet";
      $("#ext-sub").textContent = "Finish the steps below. If it is installed already, open its popup once and it shows up here.";
    } else {
      $("#ext-state").textContent = "Not installed";
      $("#ext-sub").textContent = "Add it once to Chrome, Edge or Brave, and downloads started in the browser come here.";
    }
  }

  function renderStep() {
    const s = STEPS[step];
    $("#tour-dots").innerHTML = STEPS.map((x, i) =>
      `<li class="${i < step ? "done" : i === step ? "cur" : ""}" data-step="${i}" title="${esc(x.title)}"></li>`).join("");
    $("#tour-shot").innerHTML = SHOTS[step]();
    $("#tour-n").textContent = `Step ${step + 1} of ${STEPS.length}`;
    $("#tour-title").textContent = s.title;
    $("#tour-body").textContent = s.body;
    $("#tour-actions").innerHTML = s.actions();
    $("#tour-prev").disabled = step === 0;
    $("#tour-next").textContent = step === STEPS.length - 1 ? "Done" : "Next";
  }

  async function load() {
    info = await guard(api.extInfo());
    renderStatus();
    renderStep();
  }

  async function show() {
    step = 0;
    await load();
    // already set up: jump to the last step instead of the first
    if (info?.lastSeen) { step = STEPS.length - 1; renderStep(); }
  }

  $("#tour-prev").onclick = () => { if (step > 0) { step--; renderStep(); } };
  $("#tour-next").onclick = () => {
    if (step < STEPS.length - 1) { step++; renderStep(); } else showSection("general");
  };
  $("#tour-dots").addEventListener("click", (e) => {
    const li = e.target.closest("li");
    if (li) { step = Number(li.dataset.step); renderStep(); }
  });
  $("#tour-actions").addEventListener("click", async (e) => {
    const b = e.target.closest("button");
    if (!b) return;
    if (b.dataset.act === "save") {
      const dir = await guard(api.extSave());
      if (dir) {
        toast(`Extension saved to ${dir}`);
        await guard(api.extOpenFolder());
        await load();
      }
    } else if (b.dataset.act === "folder") {
      guard(api.extOpenFolder());
    } else if (b.dataset.act === "check") {
      await load();
      toast(info?.lastSeen ? "The extension is connected" : "Not connected yet. Open the extension's popup in the browser, then check again");
    } else if (b.dataset.open) {
      guard(api.openBrowserExt(b.dataset.open));
    } else if (b.dataset.copy) {
      await clip.write(b.dataset.copy);
      toast(`${b.dataset.copy} copied, paste it in the address bar`);
    } else if (b.dataset.copyPath) {
      await clip.write(info?.folder || "");
      toast("Folder path copied");
    }
  });

  return { show };
})();
