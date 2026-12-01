// Tray panel. Rust pushes a small snapshot twice a second while this window is
// visible ("tray:update") and nothing while it is hidden, so there is no
// timer here and nothing to throttle: draw what arrives, once per frame.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (s) => document.querySelector(s);

function fmtBytes(n) {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i === 0 ? 0 : n < 10 ? 2 : 1)} ${u[i]}`;
}
const rate = (n) => `${fmtBytes(n || 0)}/s`;
// write only what changed
function setText(el, v) { if (el._t !== v) { el._t = v; el.textContent = v; } }

for (const use of document.querySelectorAll("svg.i > use")) {
  const svg = use.parentNode;
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.innerHTML = document.getElementById(use.getAttribute("href").slice(1)).innerHTML;
}

const rows = new Map(); // id -> element
const list = $("#tp-list");
let snap = null;
let queued = false;

function rowEl(it) {
  const el = document.createElement("div");
  el.className = "tp-row";
  el.setAttribute("role", "listitem");
  el.innerHTML = `<div class="tp-line"><span class="tp-name"></span><span class="tp-sp mono"></span></div>
    <div class="bar"><div class="fill"></div></div>`;
  el._r = { name: el.querySelector(".tp-name"), sp: el.querySelector(".tp-sp"), bar: el.querySelector(".bar"), fill: el.querySelector(".fill") };
  return el;
}

function draw() {
  queued = false;
  if (!snap) return;
  setText($("#tp-down"), rate(snap.down));
  setText($("#tp-up"), rate(snap.up));
  setText($("#tp-count"), snap.active
    ? `${snap.active} active${snap.queued ? `, ${snap.queued} waiting` : ""}`
    : snap.queued ? `${snap.queued} waiting` : "");

  const ids = snap.items.map((i) => i.id).join(",");
  if (list.dataset.ids !== ids) {
    list.dataset.ids = ids;
    const keep = new Set();
    let prev = null;
    for (const it of snap.items) {
      let el = rows.get(it.id);
      if (!el) { el = rowEl(it); rows.set(it.id, el); }
      keep.add(it.id);
      const want = prev ? prev.nextSibling : list.firstChild;
      if (el !== want) list.insertBefore(el, want);
      prev = el;
    }
    for (const [id, el] of rows) if (!keep.has(id)) { el.remove(); rows.delete(id); }
  }
  for (const it of snap.items) {
    const r = rows.get(it.id)._r;
    setText(r.name, it.name);
    r.name.title = it.name;
    setText(r.sp, it.seeding ? `Seeding · ↑ ${rate(it.upSpeed)}` : it.progress == null ? rate(it.speed)
      : `${(it.progress * 100).toFixed(it.progress >= 0.1 ? 0 : 1)}%${it.speed ? ` · ${rate(it.speed)}` : ""}`);
    const show = !it.seeding;
    if (r.bar._s !== show) { r.bar._s = show; r.bar.style.display = show ? "" : "none"; }
    const tf = `scaleX(${it.progress ?? 0})`;
    if (r.fill._tf !== tf) { r.fill._tf = tf; r.fill.style.transform = tf; }
  }
  $("#tp-empty").classList.toggle("hidden", snap.items.length > 0);
  list.classList.toggle("hidden", snap.items.length === 0);
  const more = snap.more ? `+${snap.more} more` : "";
  list.dataset.more = more;
  $("#tp-resume").disabled = !snap.canResume;
  $("#tp-stop").disabled = !snap.canStop;
  fit();
}
function schedule() {
  if (queued) return;
  queued = true;
  requestAnimationFrame(draw);
}

// Tell Rust how tall the content is, so the window fits it.
let lastHeight = 0;
async function fit() {
  const h = Math.ceil($("#tp").getBoundingClientRect().height);
  if (h === lastHeight || h < 10) return;
  lastHeight = h;
  await invoke("tray_panel_resize", { height: h });
}

async function loadLook() {
  try {
    const s = await invoke("get_settings");
    Theme.apply(s.theme, s.accent);
  } catch { /* keep the cached look */ }
}

listen("tray:update", (e) => { snap = e.payload; schedule(); });
listen("tray:show", () => { loadLook(); });

$("#tp-resume").onclick = () => invoke("start_all");
$("#tp-stop").onclick = () => invoke("pause_all");
$("#tp-open").onclick = () => invoke("tray_panel_open_app");
document.addEventListener("keydown", (e) => { if (e.key === "Escape") invoke("tray_panel_hide"); });
document.addEventListener("contextmenu", (e) => e.preventDefault());

(async () => {
  await loadLook();
  snap = { down: 0, up: 0, active: 0, queued: 0, canResume: false, canStop: false, items: [], more: 0 };
  draw();
  await fit();
  invoke("tray_panel_ready"); // the window shows once it is drawn and sized
})();
