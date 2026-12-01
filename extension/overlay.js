// DownLite button on video players.
//
// When the mouse is over a video, a small white, see-through DownLite button
// appears in the video's top right corner, the spot players leave empty. It
// fades out with the player's own controls (shortly after the mouse stops) and
// a click hands the video to DownLite. It lives in a closed shadow root, so the
// page's styles cannot reach it and its clicks never reach the player.
(() => {
  if (window.__downliteOverlay) return;
  window.__downliteOverlay = true;

  const MIN_W = 200, MIN_H = 120; // smaller videos are previews and ads
  const INSET = 12;
  const IDLE_MS = 2600;           // players hide their controls after about this long

  let enabled = true;
  try {
    chrome.storage.local.get({ videoButton: true }, (s) => { enabled = s.videoButton !== false; });
    chrome.storage.onChanged.addListener((c) => {
      if (c.videoButton) { enabled = c.videoButton.newValue !== false; if (!enabled) hide(true); }
    });
  } catch { /* extension reloaded: this copy of the script is orphaned */ }

  const host = document.createElement("downlite-video-button");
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
  .b:hover, .b.busy, .b.done, .b.bad { opacity: 1; background: rgba(18,18,20,.62); border-color: rgba(255,255,255,.4); gap: 7px; }
  .b:active { transform: scale(.95); }
  svg { width: 16px; height: 16px; flex: none; fill: #fff; overflow: visible; filter: drop-shadow(0 1px 1px rgba(0,0,0,.35)); }
  .arrow { transition: transform .25s ease; }
  .b:hover .arrow { transform: translateY(14px); }
  .t { max-width: 0; overflow: hidden; opacity: 0; transition: max-width .22s ease, opacity .18s ease; text-shadow: 0 1px 2px rgba(0,0,0,.4); }
  .b:hover .t, .b.busy .t, .b.done .t, .b.bad .t { max-width: 240px; opacity: 1; }
  .b.done { border-color: rgba(120,220,150,.7); }
  .b.bad { border-color: rgba(255,120,110,.75); }
  .b.busy svg { animation: pulse 1s ease-in-out infinite; }
  @keyframes pulse { 50% { opacity: .35; } }
  @media (prefers-reduced-motion: reduce) { .b, .t, .arrow { transition: none; } .b.busy svg { animation: none; } }
</style>
<div class="b" role="button" tabindex="-1" aria-label="Download with DownLite" title="">
  <svg viewBox="30 30 196 196" aria-hidden="true"><rect x="40" y="40" width="80" height="80" rx="18"/><rect x="136" y="40" width="80" height="80" rx="18"/><rect x="40" y="136" width="80" height="80" rx="18"/><path class="arrow" d="M164 142 L188 142 L188 172 L212 172 L176 208 L140 172 L164 172Z" stroke="#fff" stroke-width="8" stroke-linejoin="round"/></svg>
  <span class="t">Download with DownLite</span>
</div>`;
  const btn = root.querySelector(".b");
  const label = root.querySelector(".t");

  let video = null;     // the video the button sits on
  let idle = 0;
  let overBtn = false;
  let status = "";      // "", busy, done, bad

  function attach() {
    const parent = document.fullscreenElement || document.webkitFullscreenElement || document.documentElement;
    if (host.parentNode !== parent) parent.appendChild(host);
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
    const right = Math.min(r.right, innerWidth) - INSET;
    btn.style.top = `${Math.round(top)}px`;
    btn.style.right = `${Math.round(innerWidth - right)}px`;
    btn.style.left = "auto";
  }

  function show(v) {
    if (!enabled) return;
    attach();
    video = v;
    place();
    btn.classList.add("show");
    clearTimeout(idle);
    idle = setTimeout(() => { if (!overBtn && !status) hide(); }, IDLE_MS);
  }
  function hide(now = false) {
    clearTimeout(idle);
    btn.classList.remove("show");
    if (now) video = null;
  }

  let pending = false, lastX = 0, lastY = 0;
  function onMove(e) {
    lastX = e.clientX; lastY = e.clientY;
    if (pending || !enabled) return;
    pending = true;
    requestAnimationFrame(() => {
      pending = false;
      if (overBtn) return;
      const v = videoAt(lastX, lastY);
      if (v) show(v);
      else if (btn.classList.contains("show") && !status) {
        clearTimeout(idle);
        idle = setTimeout(() => { if (!overBtn) hide(); }, 250);
      }
    });
  }
  addEventListener("mousemove", onMove, { capture: true, passive: true });
  addEventListener("scroll", () => video && btn.classList.contains("show") && place(), { capture: true, passive: true });
  addEventListener("resize", () => video && place(), { passive: true });
  document.addEventListener("fullscreenchange", () => { attach(); place(); });
  document.addEventListener("webkitfullscreenchange", () => { attach(); place(); });
  document.documentElement.addEventListener("mouseleave", () => { if (!overBtn && !status) hide(); });

  btn.addEventListener("mouseenter", () => { overBtn = true; clearTimeout(idle); });
  btn.addEventListener("mouseleave", () => {
    overBtn = false;
    clearTimeout(idle);
    idle = setTimeout(() => { if (!status) hide(); }, IDLE_MS);
  });

  // Our clicks are caught on the window, in the capture phase, before any of
  // the page's own listeners can swallow them, and they stop there: the page
  // and its player never see them (a click on a player would pause it).
  // Outside a closed shadow root every event from inside it has the host as
  // its target. (An earlier version stopped them on the host itself, in the
  // capture phase, which also kept them from the button: clicks did nothing.)
  const ours = (e) => e.target === host || (e.composedPath && e.composedPath().includes(host));
  for (const type of ["pointerdown", "pointerup", "mousedown", "mouseup", "click", "auxclick", "dblclick", "touchstart", "touchend"]) {
    window.addEventListener(type, (e) => {
      if (!ours(e)) return;
      e.stopImmediatePropagation();
      e.preventDefault();
      if (type === "click" && e.button === 0) send();
    }, true);
  }

  function setStatus(s, text, ms) {
    status = s;
    btn.classList.remove("busy", "done", "bad");
    if (s) btn.classList.add(s);
    label.textContent = text;
    if (ms) setTimeout(() => {
      if (status !== s) return;
      setStatus("", "Download with DownLite");
      if (!overBtn) { clearTimeout(idle); idle = setTimeout(hide, 900); }
    }, ms);
  }

  async function send() {
    if (status === "busy" || !video) return;
    setStatus("busy", "Sending to DownLite");
    try {
      const res = await chrome.runtime.sendMessage({
        type: "video",
        src: video.currentSrc || video.src || "",
        pageUrl: location.href,
        title: document.title,
      });
      if (res?.ok) setStatus("done", res.note || "Sent to DownLite", 2600);
      else setStatus("bad", res?.error || "Could not reach DownLite", 4200);
    } catch {
      setStatus("bad", "Reload this page: the extension was updated", 4200);
    }
  }
})();
