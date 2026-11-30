// Flow chart for the selected download (canvas, no libraries).
//
// Above the axis: speed over the last minute as stacked connection lines, so
// the outer amber line is the total and each band is one connection. Below,
// the same flow reflected in grey, or for torrents the upload speed. The
// chart scrolls continuously and its scale eases, so the lines move with the
// transfer. When a download stops its line drops to zero and keeps sliding
// out to the left at the same smooth pace.

const Flow = (() => {
  const WINDOW_MS = 60_000;
  const KEEP = 160; // samples kept per download (~80 s at 2 per second)
  const HUES = ["#4cc38a", "#5aa9e6", "#e57aa8", "#a78bfa", "#5fd4c8", "#f08a5d"];

  /** id -> { samples: [{t, total, pct, segs: Map(start -> {speed, pct})}], last: Map(start -> {bytes, t}) } */
  const history = new Map();
  let canvas = null;
  let ctx = null;
  let selected = null;
  let scaleMax = 1;      // eased top scale in bytes/s
  let upMax = 1;         // eased scale of the upload half (torrents)
  let running = false;

  function sample(items) {
    const now = performance.now();
    for (const d of items) {
      const active = d.status === "downloading" || d.status === "connecting" || !!d.seeding;
      let h = history.get(d.id);
      if (!active) {
        if (h) {
          h.last.clear(); // the next run starts fresh deltas
          // one zero sample, so the line falls to the axis instead of
          // carrying the last speed on to "now"
          const last = h.samples.at(-1);
          if (last && (last.total > 0 || last.up > 0)) {
            const segs = new Map([...last.segs].map(([k, v]) => [k, { ...v, speed: 0 }]));
            h.samples.push({ t: now, total: 0, up: last.up == null ? null : 0, pct: last.pct, segs });
            if (h.samples.length > KEEP) h.samples.shift();
          }
        }
        continue;
      }
      if (!h) history.set(d.id, (h = { samples: [], last: new Map(), ema: new Map() }));
      const segs = new Map();
      for (const s of d.segments) {
        const len = s.end - s.start;
        const prev = h.last.get(s.start);
        let speed = 0;
        if (prev && now > prev.t) speed = Math.max(0, ((s.downloaded - prev.bytes) * 1000) / (now - prev.t));
        // writes land in 256 KB blocks, so smooth the per-connection speed
        const smooth = (h.ema.get(s.start) ?? speed) * 0.6 + speed * 0.4;
        h.ema.set(s.start, smooth);
        h.last.set(s.start, { bytes: s.downloaded, t: now });
        segs.set(s.start, { speed: smooth, pct: len > 0 ? s.downloaded / len : 1, done: s.downloaded >= len });
      }
      const pct = d.totalSize ? d.downloaded / d.totalSize : 0;
      h.samples.push({ t: now, total: d.speed, up: d.kind === "torrent" ? d.uploadSpeed || 0 : null, pct, segs });
      if (h.samples.length > KEEP) h.samples.shift();
    }
    // forget downloads that were removed
    for (const id of history.keys()) if (!items.some((d) => d.id === id)) history.delete(id);
  }

  function attach(el) {
    canvas = el;
    ctx = canvas.getContext("2d");
    new ResizeObserver(() => resize()).observe(canvas);
    resize();
  }

  function resize() {
    if (!canvas) return;
    const r = canvas.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.max(1, Math.round(r.width * dpr));
    canvas.height = Math.max(1, Math.round(r.height * dpr));
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    draw();
  }

  /** Something of the selected download is still on screen. */
  function visible() {
    const last = history.get(selected)?.samples.at(-1);
    return !!last && performance.now() - last.t < WINDOW_MS + 3000;
  }

  function select(id, isActive) {
    if (id !== selected) { scaleMax = 1; upMax = 1; }
    selected = id;
    if ((isActive || visible()) && !running) {
      running = true;
      requestAnimationFrame(loop);
    }
    if (!running) draw();
  }

  // Animate every frame while anything is on screen, also after the download
  // stopped, so the lines keep gliding instead of jumping once a second.
  function loop() {
    draw();
    if (visible()) requestAnimationFrame(loop);
    else { running = false; draw(); }
  }

  // ---------- drawing ----------
  function css(name) {
    return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  }

  /** A round step in 1024-based units, about three gridlines over `max`. */
  function niceStep(max) {
    let unit = 1;
    while (max / unit >= 1024 && unit < 1024 ** 3) unit *= 1024;
    const raw = max / unit / 3;
    const p = 10 ** Math.floor(Math.log10(raw || 1));
    const n = raw / p;
    return (n <= 1 ? 1 : n <= 2 ? 2 : n <= 5 ? 5 : 10) * p * unit;
  }

  function fmtRate(b) {
    if (b <= 0) return "0";
    const u = ["B", "K", "M", "G"];
    let i = 0;
    while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; }
    return `${Number.isInteger(b) ? b : b.toFixed(1)}${u[i]}`;
  }

  /** Monotone cubic through points: smooth, never overshoots below the axis. */
  function path(points) {
    const n = points.length;
    if (n === 0) return;
    ctx.moveTo(points[0][0], points[0][1]);
    if (n === 1) return;
    const dx = [], m = [], t = [];
    for (let i = 0; i < n - 1; i++) {
      dx[i] = points[i + 1][0] - points[i][0] || 1e-6;
      m[i] = (points[i + 1][1] - points[i][1]) / dx[i];
    }
    t[0] = m[0];
    t[n - 1] = m[n - 2];
    for (let i = 1; i < n - 1; i++) t[i] = m[i - 1] * m[i] <= 0 ? 0 : (m[i - 1] + m[i]) / 2;
    for (let i = 0; i < n - 1; i++) {
      const [x0, y0] = points[i];
      const [x1, y1] = points[i + 1];
      const h = dx[i] / 3;
      ctx.bezierCurveTo(x0 + h, y0 + t[i] * h, x1 - h, y1 - t[i + 1] * h, x1, y1);
    }
  }

  function stroke(points, color, width, glow) {
    ctx.beginPath();
    path(points);
    ctx.strokeStyle = color;
    ctx.lineWidth = width;
    ctx.shadowColor = glow ? color : "transparent";
    ctx.shadowBlur = glow ? 8 : 0;
    ctx.stroke();
    ctx.shadowBlur = 0;
  }

  let lastFrame = 0;

  function draw() {
    if (!ctx) return;
    const W = canvas.clientWidth;
    const H = canvas.clientHeight;
    ctx.clearRect(0, 0, W, H);

    const muted = css("--muted");
    const line = css("--line");
    const accent = css("--accent");
    const ghost = css("--idle-fill");
    ctx.font = `11px ${css("--mono")}`;

    const left = 48, right = 8, top = 10, bottom = 4;
    const axisH = 22;                         // time labels between the halves
    const upH = (H - top - bottom - axisH) * 0.62;
    const downH = H - top - bottom - axisH - upH;
    const yZero = top + upH;                  // speed baseline
    const yMirror = yZero + axisH;            // reflection baseline
    const plotW = W - left - right;
    const now = performance.now();
    const xOf = (t) => left + plotW * (1 - (now - t) / WINDOW_MS);

    const h = history.get(selected);
    const samples = (h?.samples ?? []).filter((s) => now - s.t <= WINDOW_MS + 1000);

    // scale eases toward the visible peak (time based), never below it
    const peak = Math.max(1, ...samples.map((s) => s.total)) * 1.12;
    const dt = Math.min(0.25, (now - (lastFrame || now)) / 1000);
    lastFrame = now;
    scaleMax += (peak - scaleMax) * Math.min(1, dt * (peak > scaleMax ? 6 : 1.2));
    if (scaleMax < peak / 1.12) scaleMax = peak / 1.12;
    const step = niceStep(scaleMax);

    // grid + labels
    ctx.textBaseline = "middle";
    ctx.textAlign = "right";
    ctx.lineWidth = 1;
    const hline = (y) => {
      ctx.strokeStyle = line;
      ctx.beginPath(); ctx.moveTo(left, Math.round(y) + 0.5); ctx.lineTo(W - right, Math.round(y) + 0.5); ctx.stroke();
    };
    for (let v = 0; v <= scaleMax * 1.001; v += step) {
      const y = yZero - (v / scaleMax) * upH;
      hline(y);
      ctx.fillStyle = muted;
      ctx.fillText(v === 0 ? "0" : `${fmtRate(v)}/s`, left - 8, y);
    }
    const hasUp = samples.some((s) => s.up != null);
    const upPeak = Math.max(1, ...samples.map((s) => s.up || 0)) * 1.12;
    upMax += (upPeak - upMax) * Math.min(1, dt * (upPeak > upMax ? 6 : 1.2));
    if (upMax < upPeak / 1.12) upMax = upPeak / 1.12;
    const lowMax = hasUp ? upMax : scaleMax;
    const lowStep = hasUp ? niceStep(upMax) : step;
    for (let v = lowStep; v <= lowMax * 1.001; v += lowStep) {
      const y = yMirror + (v / lowMax) * downH;
      hline(y);
      ctx.fillStyle = muted;
      ctx.fillText(hasUp ? `${fmtRate(v)}/s` : fmtRate(v), left - 8, y);
    }
    hline(yMirror);
    ctx.fillStyle = muted;
    for (const sec of [60, 45, 30, 15, 0]) {
      ctx.textAlign = sec === 60 ? "left" : sec === 0 ? "right" : "center";
      ctx.fillText(sec === 0 ? "now" : `-${sec}s`, left + plotW * (1 - sec / 60), yZero + axisH / 2);
    }

    if (samples.length === 0) {
      ctx.textAlign = "center";
      ctx.fillText("Speed appears here while the download runs", left + plotW / 2, top + upH / 2);
      return;
    }

    ctx.save();
    ctx.beginPath();
    ctx.rect(left, 0, plotW, H);
    ctx.clip();

    // Stacked connections: line k = connections 1..k added up, so the outer
    // line is the total speed and the gap between two lines is one connection.
    const keys = [...new Set(samples.flatMap((s) => [...s.segs.keys()]))].sort((a, b) => a - b);
    const stacks = samples.map((s) => {
      let sum = 0;
      const raw = keys.map((k) => (sum += s.segs.get(k)?.speed ?? 0));
      const fix = sum > 0 ? s.total / sum : 0; // align with the engine's total
      return raw.map((v) => v * fix);
    });
    const series = (k, y0, hh, dir) => {
      const pts = [[xOf(samples[0].t - 2500), y0]]; // rise gently from the axis
      samples.forEach((s, i) => pts.push([xOf(s.t), y0 - dir * (stacks[i][k] / scaleMax) * hh]));
      pts.push([xOf(now), pts.at(-1)[1]]);   // carry to "now": no jump at the edge
      return pts;
    };
    const live = now - samples.at(-1).t < 1500;
    const n = keys.length;

    if (hasUp) {
      // torrents: upload speed below the axis, in blue
      const pts = [[xOf(samples[0].t - 2500), yMirror]];
      samples.forEach((s) => pts.push([xOf(s.t), yMirror + ((s.up || 0) / lowMax) * downH]));
      pts.push([xOf(now), pts.at(-1)[1]]);
      stroke(pts, "#5aa9e6", 1.5, true);
    } else {
      // reflection below, in grey
      for (let k = 0; k < n; k++) stroke(series(k, yMirror, downH, -1), ghost, 1, false);
    }

    // soft fill under the total
    if (n) {
      const outer = series(n - 1, yZero, upH, 1);
      const grad = ctx.createLinearGradient(0, yZero - upH, 0, yZero);
      grad.addColorStop(0, `${accent}2e`);
      grad.addColorStop(1, `${accent}00`);
      ctx.beginPath();
      path(outer);
      ctx.lineTo(outer.at(-1)[0], yZero);
      ctx.lineTo(outer[0][0], yZero);
      ctx.closePath();
      ctx.fillStyle = grad;
      ctx.fill();
    }
    // inner lines in hues, the outer one (total) in amber with a glow
    for (let k = 0; k < n; k++) {
      const outerLine = k === n - 1;
      ctx.globalAlpha = outerLine ? 1 : 0.8;
      stroke(series(k, yZero, upH, 1), outerLine ? accent : HUES[k % HUES.length], outerLine ? 2 : 1.25, true);
      ctx.globalAlpha = 1;
    }

    if (live && n) {
      const [hx, hy] = series(n - 1, yZero, upH, 1).at(-1);
      ctx.beginPath();
      ctx.arc(hx - 2, hy, 3, 0, Math.PI * 2);
      ctx.fillStyle = accent;
      ctx.shadowColor = accent;
      ctx.shadowBlur = 10;
      ctx.fill();
      ctx.shadowBlur = 0;
    }
    ctx.restore();
  }

  return { sample, attach, select, draw };
})();
