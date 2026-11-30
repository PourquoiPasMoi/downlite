// DownLite UI. It talks to the Rust engine only through `api` and the two
// events below, so the whole interface can be replaced without touching Rust.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const api = {
  probe: (url, headers) => invoke("probe_url", { url, headers }),
  add: (url, fileName, saveDir, start, headers) =>
    invoke("add_download", { url, fileName, saveDir, start, headers }),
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
};
// Events: "downloads:update" (full list) and "external:add" (from the browser).

const $ = (s) => document.querySelector(s);
const $$ = (s) => [...document.querySelectorAll(s)];
const state = { items: [], filter: "all", selected: null, settings: null };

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
const icon = (name) => `<svg class="i"><use href="#i-${name}"/></svg>`;
const CATEGORY_ICON = { Compressed: "package", Documents: "doc", Music: "music", Programs: "app", Video: "film", General: "file" };
const isActive = (d) => ["connecting", "downloading"].includes(d.status);
const canResume = (d) => ["paused", "error"].includes(d.status);
const canStop = (d) => ["queued", "connecting", "downloading"].includes(d.status) && !d.stopping;
function percent(d) {
  if (d.totalSize) return Math.min(100, (d.downloaded / d.totalSize) * 100);
  return d.status === "completed" ? 100 : 0;
}
const selectedItem = () => state.items.find((x) => x.id === state.selected);

// ---------- rendering ----------
function matches(d, f) {
  if (f === "all") return true;
  if (f === "finished") return d.status === "completed";
  if (f === "unfinished") return d.status !== "completed";
  if (f === "active") return isActive(d) || d.status === "queued";
  if (f.startsWith("cat:")) return d.category === f.slice(4);
  return true;
}

const visualState = (d) => (d.stopping ? "stopping" : d.status);

/** Status cell: [dot] label [pct], plus a bar for anything unfinished. */
function statusParts(d) {
  const pct = `${percent(d).toFixed(1)}%`;
  switch (visualState(d)) {
    case "stopping": return { dot: false, text: "Stopping", pct, bar: true };
    case "downloading": return { dot: false, text: "", pct, bar: true };
    case "connecting": return { dot: false, text: "Connecting", pct: "", bar: true };
    case "queued": return { dot: false, text: "Queued", pct: d.downloaded ? pct : "", bar: true };
    case "paused": return { dot: false, text: "Stopped", pct: d.totalSize ? pct : "", bar: true };
    case "completed": return { dot: true, text: "Complete", pct: "", bar: false };
    case "error": return { dot: true, text: "Failed", pct: "", bar: false };
    default: return { dot: false, text: d.status, pct: "", bar: false };
  }
}
function sizeText(d) {
  if (d.totalSize == null) return fmtBytes(d.downloaded);
  return d.status === "completed" ? fmtBytes(d.totalSize) : fmtPair(d.downloaded, d.totalSize);
}
/** Gaps in the row bar where the file is split between connections. */
function ticksHTML(d) {
  if (!d.totalSize || d.segments.length < 2) return "";
  return d.segments.slice(1)
    .map((s) => `<span class="tick" style="left:${((s.start / d.totalSize) * 100).toFixed(3)}%"></span>`)
    .join("");
}

function rowHTML(d) {
  return `<tr data-id="${d.id}">
    <td class="c-name"><div class="name">${icon(CATEGORY_ICON[d.category] ?? "file")}<span></span></div></td>
    <td class="c-size num"></td>
    <td class="c-progress"><div class="status">
      <div class="status-line"><span class="dot"></span><span class="txt"></span><span class="pct"></span></div>
      <div class="bar"><div class="fill"></div><div class="ticks"></div></div>
    </div></td>
    <td class="c-speed num"></td>
    <td class="c-eta num"></td>
    <td class="c-date"></td>
  </tr>`;
}

/** Update a row in place, so the progress fill slides instead of jumping. */
function updateRow(tr, d) {
  tr.className = `st-${visualState(d)}${d.id === state.selected ? " selected" : ""}`;
  tr.querySelector(".name span").textContent = d.fileName;
  tr.cells[0].title = d.fileName;
  tr.cells[1].textContent = sizeText(d);
  const p = statusParts(d);
  tr.querySelector(".dot").style.display = p.dot ? "" : "none";
  tr.querySelector(".txt").textContent = p.text;
  tr.querySelector(".pct").textContent = p.pct;
  tr.cells[2].title = d.status === "error" ? d.error ?? "" : "";
  const bar = tr.querySelector(".bar");
  bar.style.display = p.bar ? "" : "none";
  bar.querySelector(".fill").style.transform = `scaleX(${percent(d) / 100})`;
  const ticks = bar.querySelector(".ticks");
  const key = `${d.segments.length}:${d.totalSize}`;
  if (ticks.dataset.key !== key) { ticks.dataset.key = key; ticks.innerHTML = ticksHTML(d); }
  tr.cells[3].textContent = d.speed ? `${fmtBytes(d.speed)}/s` : "";
  tr.cells[4].textContent = fmtTime(d.eta);
  tr.cells[5].textContent = fmtDate(d.createdAt);
}

function render() {
  const rows = state.items.filter((d) => matches(d, state.filter)).reverse(); // newest first
  const body = $("#rows");
  const ids = rows.map((d) => d.id).join(",");
  if (body.dataset.ids !== ids) {
    body.dataset.ids = ids;
    body.innerHTML = rows.map(rowHTML).join("");
  }
  [...body.rows].forEach((tr, i) => updateRow(tr, rows[i]));

  const empty = rows.length === 0;
  $("#empty").classList.toggle("hidden", !empty);
  if (empty) {
    const label = $(`#sidebar a[data-filter="${state.filter}"] span`)?.textContent;
    $("#empty-title").textContent = state.items.length === 0 ? "No downloads yet" : `Nothing in ${label}`;
    $("#btn-add-empty").classList.toggle("hidden", state.items.length > 0);
  }

  $$("#sidebar a").forEach((a) => {
    const n = state.items.filter((d) => matches(d, a.dataset.filter)).length;
    a.querySelector(".count").textContent = n || "";
  });

  const total = state.items.reduce((s, d) => s + (d.speed || 0), 0);
  $("#total-speed").innerHTML = total ? `${icon("down")}${fmtBytes(total)}/s` : "";

  renderDetails();
  updateButtons();
}

function renderDetails() {
  const d = selectedItem();
  $("#details").classList.toggle("hidden", !d);
  if (!d) return;
  $("#d-name").textContent = d.fileName;
  $("#d-name").title = d.fileName;
  const label = {
    downloading: d.speed ? `${fmtBytes(d.speed)}/s${d.eta != null ? ` · ${fmtTime(d.eta)} left` : ""}` : "Downloading",
    connecting: "Connecting",
    queued: "Queued",
    paused: "Stopped",
    completed: "Complete",
    error: d.error ? `Failed: ${d.error}` : "Failed",
  }[d.status];
  $("#d-state").textContent = d.stopping ? "Stopping" : label;
  $("#d-state").title = d.error ?? "";
  $("#d-url").textContent = d.url;
  $("#d-url").title = d.url;
  const path = `${d.saveDir}\\${d.fileName}`;
  $("#d-path").textContent = path;
  $("#d-path").title = path;
  $("#d-resume").textContent = d.resumable ? "Supported" : "Not supported, one connection, restarts from zero";
  $("#d-open").disabled = d.status !== "completed";
  $("#d-url-btn").disabled = isActive(d) || d.status === "completed";

  const total = d.totalSize || 0;
  $("#d-conns").textContent = isActive(d)
    ? `${d.connections} connections · ${d.segments.length} segments`
    : `${d.segments.length} segments`;
  $("#d-progress").textContent = total ? `${fmtBytes(d.downloaded)} · ${percent(d).toFixed(1)}%` : fmtBytes(d.downloaded);
  $("#d-total").textContent = total ? fmtBytes(total) : "";

  $(".filemap").classList.toggle("hidden", !total || d.segments.length === 0);
  Flow.select(d.id, isActive(d));
  $("#flow-pct").textContent = total ? `${percent(d).toFixed(1)}%` : "";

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
      return `<div class="seg" style="left:${left}%;width:${width}%"><div class="fill"></div><div class="head"></div></div>`;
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
  t.classList.remove("hidden");
  clearTimeout(toast._t);
  toast._t = setTimeout(() => t.classList.add("hidden"), 4000);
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
  copy: async (d) => { await navigator.clipboard.writeText(d.url); toast("Address copied"); },
  address: (d) => openUrlDialog(d),
  delete: (d) => openDelete(d),
};

$("#rows").addEventListener("click", (e) => {
  const tr = e.target.closest("tr");
  if (!tr) return;
  state.selected = tr.dataset.id;
  render();
});
$("#rows").addEventListener("dblclick", (e) => {
  const tr = e.target.closest("tr");
  const d = tr && state.items.find((x) => x.id === tr.dataset.id);
  if (!d) return;
  if (d.status === "completed") actions.open(d);
  else if (canResume(d)) actions.resume(d);
  else if (canStop(d)) actions.stop(d);
});

// Right-click menu
const ctx = $("#ctx");
$("#rows").addEventListener("contextmenu", (e) => {
  const tr = e.target.closest("tr");
  if (!tr) return;
  e.preventDefault();
  state.selected = tr.dataset.id;
  render();
  const d = selectedItem();
  const enable = {
    open: d.status === "completed",
    folder: true,
    resume: canResume(d),
    stop: canStop(d),
    restart: !isActive(d),
    copy: true,
    address: !isActive(d) && d.status !== "completed",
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

$$("#sidebar a").forEach((a) =>
  a.addEventListener("click", () => {
    $$("#sidebar a").forEach((x) => x.classList.remove("active"));
    a.classList.add("active");
    state.filter = a.dataset.filter;
    render();
  }));

$("#btn-resume").onclick = () => selectedItem() && actions.resume(selectedItem());
$("#btn-stop").onclick = () => selectedItem() && actions.stop(selectedItem());
const allMenu = $("#allmenu");
$("#btn-all").onclick = (e) => { e.stopPropagation(); allMenu.classList.toggle("hidden"); };
allMenu.addEventListener("click", () => allMenu.classList.add("hidden"));
document.addEventListener("click", (e) => { if (!e.target.closest(".menu-wrap")) allMenu.classList.add("hidden"); });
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

// ---------- add dialog ----------
const dlgAdd = $("#dlg-add");
let probed = null;       // ProbeInfo for the single checked link
let addHeaders = null;   // Cookie/Referer/User-Agent from the browser

function urlsFromBox() {
  return $("#add-urls").value.split(/\s+/).map((s) => s.trim()).filter(Boolean);
}
function addError(msg) {
  $("#add-error").textContent = msg || "";
  $("#add-error").classList.toggle("hidden", !msg);
}
async function openAdd({ url = "", headers = null, fileName = null, fromBrowser = false } = {}) {
  probed = null;
  addHeaders = headers;
  $("#add-title").textContent = fromBrowser ? (headers?.length ? "Download from browser" : "Download copied address") : "Add download";
  $("#add-urls").value = url;
  $("#add-info").classList.add("hidden");
  addError("");
  if (!url) {
    try {
      const clip = (await navigator.clipboard.readText()).trim();
      if (/^https?:\/\/\S+$/i.test(clip)) $("#add-urls").value = clip;
    } catch { /* clipboard not available */ }
  }
  if (!dlgAdd.open) dlgAdd.showModal();
  $("#add-urls").focus();
  if (urlsFromBox().length === 1) {
    const info = await checkLink();
    if (info && fileName) $("#add-name").value = fileName;
    if (info) $("#add-start").focus();
  }
}
$("#btn-add").onclick = () => openAdd();
$("#btn-add-empty").onclick = () => openAdd();
$("#add-cancel").onclick = () => dlgAdd.close();
$("#add-urls").addEventListener("input", () => {
  probed = null;
  $("#add-info").classList.add("hidden");
});

async function checkLink() {
  const urls = urlsFromBox();
  addError("");
  if (urls.length !== 1) {
    addError(urls.length ? "Checking works on one address at a time. Several addresses are added directly" : "Paste an address first");
    return null;
  }
  $("#add-check").disabled = true;
  $("#add-check").textContent = "Checking";
  try {
    probed = await api.probe(urls[0], addHeaders);
    $("#add-name").value = probed.fileName;
    $("#add-dir").value = probed.suggestedDir;
    $("#add-meta").textContent =
      `${probed.totalSize != null ? fmtBytes(probed.totalSize) : "Unknown size"} · ` +
      `${probed.category} · ${probed.resumable ? "resumable, multiple connections" : "not resumable, one connection"}`;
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

async function submitAdd(start) {
  const urls = urlsFromBox();
  if (!urls.length) return addError("Paste an address first");
  for (const b of ["#add-start", "#add-later"]) $(b).disabled = true;
  addError("");
  const failures = [];
  try {
    if (urls.length === 1 && probed) {
      const d = await api.add(urls[0], $("#add-name").value, $("#add-dir").value, start, addHeaders);
      state.selected = d.id;
    } else {
      for (const u of urls) {
        try {
          const d = await api.add(u, null, null, start, addHeaders);
          state.selected = d.id;
        } catch (e) {
          failures.push({ u, e });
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
function openDelete(d) {
  delTarget = d.id;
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
  await guard(api.remove(delTarget, $("#del-file").checked));
  if (state.selected === delTarget) state.selected = null;
  await refresh();
};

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
$("#btn-settings").onclick = async () => {
  const s = (state.settings = await guard(api.getSettings()));
  if (!s) return;
  $("#s-dir").value = s.downloadDir;
  $("#s-cat").checked = s.categorize;
  $("#s-conns").value = s.connections;
  $("#s-active").value = s.maxActive;
  $("#s-limit").value = s.speedLimitKbps;
  $("#s-tray").checked = s.minimizeToTray;
  $("#s-notify").checked = s.notify;
  $("#s-confirm").checked = s.confirmBrowserDownloads;
  $("#s-autostart").checked = s.startWithWindows;
  $("#s-clip").checked = s.monitorClipboard;
  $("#s-error").classList.add("hidden");
  dlgSet.showModal();
};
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
      startWithWindows: $("#s-autostart").checked,
      monitorClipboard: $("#s-clip").checked,
    });
    dlgSet.close();
    toast("Settings saved");
  } catch (e) {
    $("#s-error").textContent = String(e);
    $("#s-error").classList.remove("hidden");
  }
};

// ---------- keyboard ----------
document.addEventListener("keydown", (e) => {
  if (document.querySelector("dialog[open]")) return;
  const d = selectedItem();
  if (e.ctrlKey && e.key.toLowerCase() === "n") { e.preventDefault(); openAdd(); }
  else if (e.key === "Delete" && d) openDelete(d);
  else if (e.key === " " && d && canStop(d)) { e.preventDefault(); actions.stop(d); }
  else if (e.key === "Enter" && d) { if (canResume(d)) actions.resume(d); else if (d.status === "completed") actions.open(d); }
  else if (e.key === "Escape") { ctx.classList.add("hidden"); allMenu.classList.add("hidden"); }
});
document.addEventListener("paste", (e) => {
  if (document.querySelector("dialog[open]")) return;
  const text = e.clipboardData?.getData("text")?.trim();
  if (text && /^https?:\/\//i.test(text)) openAdd({ url: text });
});

// ---------- data ----------
async function refresh() {
  state.items = await api.list();
  Flow.sample(state.items);
  render();
}
listen("downloads:update", (e) => {
  state.items = e.payload;
  Flow.sample(state.items);
  render();
});
Flow.attach($("#flow-canvas"));

// ---------- resizable bottom panel ----------
(() => {
  const panel = $("#details");
  const handle = $("#details-resizer");
  const DEFAULT = 340;
  const clamp = (h) => Math.round(Math.max(160, Math.min(window.innerHeight - 180, h)));
  const apply = (h) => panel.style.setProperty("--details-h", `${clamp(h)}px`);
  let saved = DEFAULT;
  try { saved = Number(localStorage.getItem("downlite.detailsHeight")) || DEFAULT; } catch {}
  apply(saved);

  handle.addEventListener("pointerdown", (e) => {
    e.preventDefault();
    handle.setPointerCapture(e.pointerId);
    handle.classList.add("dragging");
    document.body.classList.add("resizing");
    const startY = e.clientY;
    const startH = panel.getBoundingClientRect().height;
    const move = (ev) => apply(startH + (startY - ev.clientY));
    const up = () => {
      handle.removeEventListener("pointermove", move);
      handle.classList.remove("dragging");
      document.body.classList.remove("resizing");
      try { localStorage.setItem("downlite.detailsHeight", String(panel.getBoundingClientRect().height)); } catch {}
    };
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", up, { once: true });
  });
  handle.addEventListener("dblclick", () => {
    apply(DEFAULT);
    try { localStorage.removeItem("downlite.detailsHeight"); } catch {}
  });
  window.addEventListener("resize", () => apply(panel.getBoundingClientRect().height));
})();
listen("external:add", (e) => {
  const d = e.payload;
  const headers = [];
  if (d.cookies) headers.push(["Cookie", d.cookies]);
  if (d.referrer) headers.push(["Referer", d.referrer]);
  if (d.userAgent) headers.push(["User-Agent", d.userAgent]);
  openAdd({ url: d.url, headers, fileName: d.fileName, fromBrowser: true });
});
(async () => {
  state.settings = await guard(api.getSettings());
  renderScheduleBadge();
  refresh();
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
window.addEventListener("resize", () => windowAction("state"));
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
(() => {
  const splash = $("#splash");
  const body = document.body;
  const finish = () => {
    body.classList.remove("booting");
    splash.remove();
  };
  if (matchMedia("(prefers-reduced-motion: reduce)").matches) return finish();

  setTimeout(() => {
    // Fly the big mark onto the small one in the title bar (FLIP).
    const mark = $("#splash-mark");
    const from = mark.getBoundingClientRect();
    const to = $(".brand-mark").getBoundingClientRect();
    splash.classList.add("leaving");
    const s = to.width / from.width;
    mark.style.transform = `translate(${to.left - from.left}px, ${to.top - from.top}px) scale(${s})`;
    mark.style.borderRadius = `${6 / s}px`;
    setTimeout(() => {
      body.classList.remove("booting");
      body.classList.add("entering");
      splash.classList.add("done");
    }, 420);
    setTimeout(() => {
      splash.remove();
      body.classList.remove("entering");
    }, 1000);
  }, 1250);
})();
