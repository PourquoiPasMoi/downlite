// DownLite button on video players.
//
// When the mouse is over a video, a small white, see-through DownLite button
// appears in the video's top right corner, the spot players leave empty. It
// fades out with the player's own controls (shortly after the mouse stops).
// A click asks DownLite which qualities the video has and lists them right
// there; picking one starts the download in DownLite, in the background.
//
// Everything lives in a closed shadow root, so the page's styles cannot reach
// it and its clicks never reach the player.
(() => {
  const TAG = "downlite-video-button";
  const RETIRE = "downlite-overlay-retire";

  // A newer copy of this script takes over from an older one: after the
  // extension is updated, the copy already in a page is cut off from the
  // extension (its button would do nothing), and the new one is put in.
  let dead = false;
  document.dispatchEvent(new Event(RETIRE));
  for (const old of document.querySelectorAll(TAG)) old.remove();

  const MIN_W = 200, MIN_H = 120; // smaller videos are previews and ads
  const INSET = 12;
  const IDLE_MS = 2600;           // players hide their controls after about this long
  const IDLE_LABEL = "Download with DownLite";

  let enabled = true;
  try {
    chrome.storage.local.get({ videoButton: true }, (s) => { enabled = s.videoButton !== false; });
    chrome.storage.onChanged.addListener((c) => {
      if (c.videoButton) { enabled = c.videoButton.newValue !== false; if (!enabled) { closeMenu(); hide(true); } }
    });
  } catch { /* extension reloaded: this copy of the script is orphaned */ }

  const host = document.createElement(TAG);
  host.style.cssText = "all:initial;position:fixed;top:0;left:0;width:0;height:0;z-index:2147483647;pointer-events:none;";
  const root = host.attachShadow({ mode: "closed" });
  root.innerHTML = `
<style>
  .b {
    position: fixed; display: flex; align-items: center; gap: 0; height: 34px; min-width: 34px; padding: 0 9px;
    box-sizing: border-box; border: 1px solid rgba(255,255,255,.22); border-radius: 17px;
    background: rgba(18,18,20,.38); color: #fff; opacity: 0; transform: translateY(-4px) scale(.96);
    font: 600 12.5px/1 system-ui, "Segoe UI", sans-serif; letter-spacing: .1px; white-space: nowrap;
    backdrop-filter: blur(8px) saturate(1.2); -webkit-backdrop-filter: blur(8px) saturate(1.2);
    box-shadow: 0 2px 10px rgba(0,0,0,.25); cursor: pointer; pointer-events: none; user-select: none;
    transition: opacity .18s ease, transform .18s ease, background .15s ease, border-color .15s ease, gap .2s ease;
  }
  .b.show { opacity: .78; transform: none; pointer-events: auto; }
  .b:hover, .b.busy, .b.done, .b.bad, .b.open { opacity: 1; background: rgba(18,18,20,.62); border-color: rgba(255,255,255,.4); gap: 7px; }
  .b:active { transform: scale(.95); }
  svg { width: 16px; height: 16px; flex: none; fill: #fff; overflow: visible; filter: drop-shadow(0 1px 1px rgba(0,0,0,.35)); }
  .arrow { transition: transform .25s ease; }
  .b:hover .arrow { transform: translateY(14px); }
  .t { max-width: 0; overflow: hidden; text-overflow: ellipsis; opacity: 0; transition: max-width .22s ease, opacity .18s ease; text-shadow: 0 1px 2px rgba(0,0,0,.4); }
  .b:hover .t, .b.busy .t, .b.done .t, .b.bad .t, .b.open .t { max-width: 300px; opacity: 1; }
  .b.done { border-color: rgba(120,220,150,.7); }
  .b.bad { border-color: rgba(255,120,110,.75); }
  .b.busy svg { animation: pulse 1s ease-in-out infinite; }
  @keyframes pulse { 50% { opacity: .35; } }

  .m {
    position: fixed; display: none; flex-direction: column; width: 264px; box-sizing: border-box; padding: 6px;
    border: 1px solid rgba(255,255,255,.2); border-radius: 12px; background: rgba(22,22,25,.9); color: #fff;
    font: 500 13px/1.25 system-ui, "Segoe UI", sans-serif;
    backdrop-filter: blur(14px) saturate(1.2); -webkit-backdrop-filter: blur(14px) saturate(1.2);
    box-shadow: 0 10px 34px rgba(0,0,0,.45); pointer-events: auto; user-select: none;
  }
  .m.show { display: flex; animation: drop .14s ease; }
  @keyframes drop { from { opacity: 0; transform: translateY(-4px); } }
  .h { padding: 6px 8px 8px; }
  .h b { display: block; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .h span { display: block; margin-top: 2px; font-size: 11.5px; color: rgba(255,255,255,.6); }
  .l { overflow-y: auto; min-height: 0; scrollbar-width: thin; scrollbar-color: rgba(255,255,255,.3) transparent; }
  .o { display: flex; align-items: baseline; justify-content: space-between; gap: 12px; padding: 8px; border-radius: 7px; cursor: pointer; }
  .o:hover { background: rgba(255,255,255,.14); }
  .o:active { background: rgba(255,255,255,.22); }
  .o .q { font-weight: 600; font-variant-numeric: tabular-nums; }
  .o .d { font-size: 11.5px; color: rgba(255,255,255,.62); white-space: nowrap; font-variant-numeric: tabular-nums; }
  .o.sep { margin-top: 4px; border-top: 1px solid rgba(255,255,255,.12); border-radius: 0 0 7px 7px; }
  @media (prefers-reduced-motion: reduce) { .b, .t, .arrow { transition: none; } .b.busy svg, .m.show { animation: none; } }
</style>
<div class="b" role="button" tabindex="-1" aria-label="Download with DownLite" title="">
  <svg viewBox="30 30 196 196" aria-hidden="true"><rect x="40" y="40" width="80" height="80" rx="18"/><rect x="136" y="40" width="80" height="80" rx="18"/><rect x="40" y="136" width="80" height="80" rx="18"/><path class="arrow" d="M164 142 L188 142 L188 172 L212 172 L176 208 L140 172 L164 172Z" stroke="#fff" stroke-width="8" stroke-linejoin="round"/></svg>
  <span class="t">Download with DownLite</span>
</div>
<div class="m" role="menu" aria-label="Choose a quality"><div class="h"><b></b><span></span></div><div class="l"></div></div>`;
  const btn = root.querySelector(".b");
  const label = root.querySelector(".t");
  const menu = root.querySelector(".m");
  const menuTitle = menu.querySelector(".h b");
  const menuNote = menu.querySelector(".h span");
  const list = menu.querySelector(".l");

  let video = null;     // the video the button sits on
  let idle = 0;
  let overUs = false;   // the mouse is on the button or the menu
  let status = "";      // "", busy, done, bad
  let found = null;     // what DownLite answered for this video: { info, target }

  const menuOpen = () => menu.classList.contains("show");
  const alive = () => { try { return !!chrome.runtime?.id; } catch { return false; } };

  function retire() {
    dead = true;
    clearTimeout(idle);
    host.remove();
  }
  document.addEventListener(RETIRE, retire, { once: true });

  function attach() {
    const parent = document.fullscreenElement || document.webkitFullscreenElement || document.documentElement;
    if (parent && host.parentNode !== parent) parent.appendChild(host);
  }

  function usable(v) {
    if (!v.isConnected) return false;
    const r = v.getBoundingClientRect();
    if (r.width < MIN_W || r.height < MIN_H) return false;
    const cs = getComputedStyle(v);
    return cs.visibility !== "hidden" && cs.display !== "none" && Number(cs.opacity) > 0.05;
  }

  function videoAt(x, y) {
    let best = null, bestArea = 0;
    for (const v of document.getElementsByTagName("video")) {
      const r = v.getBoundingClientRect();
      if (x < r.left || x > r.right || y < r.top || y > r.bottom) continue;
      if (!usable(v)) continue;
      const area = r.width * r.height;
      if (area > bestArea) { best = v; bestArea = area; }
    }
    return best;
  }

  function place() {
    if (!video) return;
    const r = video.getBoundingClientRect();
    // keep it inside the window when the video is partly scrolled away
    const top = Math.max(r.top, 0) + INSET;
    const right = innerWidth - (Math.min(r.right, innerWidth) - INSET);
    btn.style.top = `${Math.round(top)}px`;
    btn.style.right = `${Math.round(right)}px`;
    btn.style.left = "auto";
    if (menuOpen()) {
      const mTop = top + 34 + 6;
      menu.style.top = `${Math.round(mTop)}px`;
      menu.style.right = `${Math.round(right)}px`;
      const room = Math.min(r.bottom, innerHeight) - mTop - INSET;
      menu.style.maxHeight = `${Math.round(Math.max(150, Math.min(room, 420)))}px`;
    }
  }

  function show(v) {
    if (!enabled || dead) return;
    attach();
    if (video !== v) { closeMenu(); found = null; if (status !== "busy") setStatus("", IDLE_LABEL); }
    video = v;
    place();
    btn.classList.add("show");
    clearTimeout(idle);
    idle = setTimeout(() => { if (!overUs && !status && !menuOpen()) hide(); }, IDLE_MS);
  }
  function hide(now = false) {
    clearTimeout(idle);
    btn.classList.remove("show");
    if (now) video = null;
  }

  let pending = false, lastX = 0, lastY = 0;
  function onMove(e) {
    if (dead) return;
    lastX = e.clientX; lastY = e.clientY;
    if (pending || !enabled) return;
    pending = true;
    requestAnimationFrame(() => {
      pending = false;
      if (dead) return;
      if (!alive()) return retire();
      if (overUs || menuOpen()) return;
      const v = videoAt(lastX, lastY);
      if (v) show(v);
      else if (btn.classList.contains("show") && !status) {
        clearTimeout(idle);
        idle = setTimeout(() => { if (!overUs && !menuOpen()) hide(); }, 250);
      }
    });
  }
  addEventListener("mousemove", onMove, { capture: true, passive: true });
  addEventListener("scroll", () => !dead && video && btn.classList.contains("show") && place(), { capture: true, passive: true });
  addEventListener("resize", () => !dead && video && place(), { passive: true });
  document.addEventListener("fullscreenchange", () => { if (!dead && host.isConnected) { attach(); place(); } });
  document.addEventListener("webkitfullscreenchange", () => { if (!dead && host.isConnected) { attach(); place(); } });
  addEventListener("mouseout", (e) => { if (!dead && !e.relatedTarget && !overUs && !status && !menuOpen()) hide(); }, { capture: true, passive: true });

  for (const el of [btn, menu]) {
    el.addEventListener("mouseenter", () => { overUs = true; clearTimeout(idle); });
    el.addEventListener("mouseleave", () => {
      overUs = false;
      clearTimeout(idle);
      idle = setTimeout(() => { if (!status && !menuOpen()) hide(); }, IDLE_MS);
    });
  }

  // Our clicks are caught on the window, in the capture phase, before any of
  // the page's own listeners can swallow them, and they stop there: the page
  // and its player never see them (a click on a player would pause it).
  // Outside a closed shadow root every event from inside it has the host as
  // its target, so what was pressed is looked up by position. A press counts
  // when the button comes up (some pages cancel the click that follows) or on
  // the click itself, whichever arrives first.
  const ours = (e) => e.target === host || (e.composedPath && e.composedPath().includes(host));
  let pressed = false, actedAt = 0;
  function act(e) {
    if (performance.now() - actedAt < 350) return;
    actedAt = performance.now();
    const el = root.elementFromPoint(e.clientX, e.clientY);
    const row = el?.closest?.(".o");
    if (row) return pick(row.dataset.id);
    if (el?.closest?.(".b")) return pressButton();
  }
  for (const type of ["pointerdown", "pointerup", "mousedown", "mouseup", "click", "auxclick", "dblclick", "contextmenu", "touchstart", "touchend", "wheel"]) {
    window.addEventListener(type, (e) => {
      if (dead) return;
      if (!ours(e)) {
        if (type === "pointerdown" && menuOpen()) closeMenu(); // a press anywhere else closes the list
        return;
      }
      e.stopImmediatePropagation();
      if (type === "wheel") return; // the list scrolls, the page and the player's volume do not
      e.preventDefault();
      if (e.button) return;
      if (type === "pointerdown" || type === "mousedown") pressed = true;
      else if ((type === "pointerup" || type === "mouseup") && pressed) { pressed = false; act(e); }
      else if (type === "click") { pressed = false; act(e); }
    }, { capture: true, passive: false });
  }
  window.addEventListener("keydown", (e) => {
    if (dead || e.key !== "Escape" || !menuOpen()) return;
    e.stopImmediatePropagation();
    e.preventDefault();
    closeMenu();
  }, true);

  function setStatus(s, text, ms) {
    status = s;
    btn.classList.remove("busy", "done", "bad");
    if (s) btn.classList.add(s);
    label.textContent = text;
    if (ms) setTimeout(() => {
      if (status !== s || label.textContent !== text) return;
      setStatus("", IDLE_LABEL);
      if (!overUs && !menuOpen()) { clearTimeout(idle); idle = setTimeout(hide, 900); }
    }, ms);
  }

  function humanSize(n) {
    if (!n) return "";
    const u = ["B", "KB", "MB", "GB"];
    let i = 0;
    while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
    return `${n >= 100 || i === 0 ? Math.round(n) : n.toFixed(1)} ${u[i]}`;
  }
  function humanLength(s) {
    s = Math.round(s || 0);
    if (!s) return "";
    const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
    return h ? `${h}:${String(m).padStart(2, "0")}:${String(sec).padStart(2, "0")}` : `${m}:${String(sec).padStart(2, "0")}`;
  }

  function openMenu() {
    const { info } = found;
    menuTitle.textContent = info.title || document.title;
    menuNote.textContent = ["Choose a quality", humanLength(info.duration)].filter(Boolean).join(" · ");
    list.replaceChildren(...info.options.map((o, i) => {
      const row = document.createElement("div");
      row.className = o.audioOnly && i > 0 ? "o sep" : "o";
      row.setAttribute("role", "menuitem");
      row.dataset.id = o.id;
      const q = document.createElement("span");
      q.className = "q";
      q.textContent = o.label;
      const d = document.createElement("span");
      d.className = "d";
      d.textContent = [o.detail, o.size ? (info.source === "youtube" || info.source === "file" ? "" : "about ") + humanSize(o.size) : ""].filter(Boolean).join(" · ");
      row.append(q, d);
      return row;
    }));
    list.scrollTop = 0;
    menu.classList.add("show");
    btn.classList.add("open");
    clearTimeout(idle);
    place();
  }
  function closeMenu() {
    if (!menuOpen()) return;
    menu.classList.remove("show");
    btn.classList.remove("open");
    if (!overUs && !status) { clearTimeout(idle); idle = setTimeout(hide, 900); }
  }

  const GONE = "Reload this page: DownLite's extension was updated";
  async function ask(message) {
    if (!alive()) throw new Error(GONE);
    try {
      return await chrome.runtime.sendMessage(message);
    } catch {
      throw new Error(GONE);
    }
  }

  /** The button was pressed: list the qualities (or close the list). */
  async function pressButton() {
    if (status === "busy" || !video) return;
    if (menuOpen()) return closeMenu();
    if (found) return openMenu();
    const mine = video;
    setStatus("busy", "Looking for the qualities");
    try {
      const res = await ask({
        type: "options",
        src: video.currentSrc || video.src || "",
        pageUrl: location.href,
        title: document.title,
      });
      if (video !== mine) return setStatus("", IDLE_LABEL);
      if (!res?.ok) return setStatus("bad", res?.error || "Could not reach DownLite", 5000);
      found = res;
      setStatus("", IDLE_LABEL);
      // nothing to choose from: just start
      if (res.info.options.length === 1) return pick(res.info.options[0].id);
      openMenu();
    } catch (e) {
      setStatus("bad", e.message, 5000);
    }
  }

  /** A quality was picked: DownLite starts the download, without a window. */
  async function pick(id) {
    if (status === "busy" || !found) return;
    const { info, target } = found;
    const option = info.options.find((o) => o.id === id);
    if (!option) return;
    closeMenu();
    setStatus("busy", `Starting ${option.label}`);
    try {
      const res = await ask({ type: "pick", target, source: info.source, url: info.url, page: info.page, option: id, title: info.title });
      if (res?.ok) setStatus("done", "Downloading in DownLite", 3200);
      else setStatus("bad", res?.error || "Could not reach DownLite", 5000);
    } catch (e) {
      setStatus("bad", e.message, 5000);
    }
  }
})();
