// inkpdf's website. A pen writes the showcase document's real strokes in
// the demo window as you scroll past it, then carries on down the page,
// underlining and circling as it goes. The install section shows one
// system at a time.
"use strict";

document.documentElement.classList.replace("no-js", "js");

const rebuilders = [];

// Install: a tab per system; Linux opens first on Linux.
(() => {
  const tabs = [...document.querySelectorAll(".switcher [role=tab]")];
  if (!tabs.length) return;
  const select = (tab, focus) => {
    for (const t of tabs) {
      const on = t === tab;
      t.setAttribute("aria-selected", on);
      t.tabIndex = on ? 0 : -1;
      document.getElementById(t.getAttribute("aria-controls")).hidden = !on;
    }
    if (focus) tab.focus();
    for (const rebuild of rebuilders) rebuild();
  };
  tabs.forEach((tab, i) => {
    tab.addEventListener("click", () => select(tab));
    tab.addEventListener("keydown", (e) => {
      const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
      if (step) select(tabs[(i + step + tabs.length) % tabs.length], true);
    });
  });
  const ua = navigator.userAgent;
  const linux = /Linux/.test(ua) && !/Android/.test(ua);
  select(document.getElementById(linux ? "tab-linux" : "tab-windows"));
  for (const link of document.querySelectorAll("[data-show]")) {
    link.addEventListener("click", () => select(document.getElementById("tab-" + link.dataset.show)));
  }
})();

// The pen.
(() => {
  const demo = document.querySelector(".demo");
  if (!demo || matchMedia("(prefers-reduced-motion: reduce)").matches) return;

  const clamp = (v, lo = 0, hi = 1) => Math.min(hi, Math.max(lo, v));
  const ease = (v) => v * v * (3 - 2 * v);
  const pen = document.querySelector(".pen");
  const trail = document.querySelector(".trail path");
  const stage = demo.querySelector(".stage");
  const paper = demo.querySelector(".paper");
  const sheet = demo.querySelector(".sheet");
  const tools = {};
  for (const t of demo.querySelectorAll(".tool[data-tool]")) tools[t.dataset.tool] = t;
  const penDot = tools.pen.querySelector(".dot");
  const steps = {};
  for (const li of demo.querySelectorAll(".steps li")) steps[li.dataset.step] = li;
  const wide = matchMedia("(min-width: 60.01rem)");

  // The demo's timeline: each stroke takes about as long as it took to
  // write, with a short lift between strokes, a longer one when the tool
  // changes, and a moment where the page scrolls up before the highlighter.
  const pace = { shapes: 420, pen: 150, marker: 520 };
  let firstPen = null;
  let lastStep = null;
  let panStart = 0;
  let panEnd = 0;
  let t = 0.3;
  const strokes = [...demo.querySelectorAll(".ink")].map((path) => {
    const tool = path.dataset.tool;
    const color = path.dataset.color;
    if (tool === "pen" && !firstPen) firstPen = color;
    const step = tool === "pen" ? (color === firstPen ? "pen-1" : "pen-2") : tool;
    if (lastStep && step !== lastStep) {
      if (step === "marker") {
        panStart = t + 0.15;
        panEnd = panStart + 1;
        t = panEnd + 0.15;
      } else {
        t += 0.7;
      }
    } else if (lastStep) {
      t += 0.07;
    }
    lastStep = step;
    const length = path.getTotalLength();
    const start = t;
    t += Math.max(0.05, length / pace[tool]);
    path.style.strokeDasharray = `${length} ${length}`;
    path.style.strokeDashoffset = length;
    const a = path.getPointAtLength(0);
    const b = path.getPointAtLength(length);
    return {
      path, tool, color, step, length, start, end: t,
      from: { x: a.x, y: a.y }, to: { x: b.x, y: b.y },
      filled: (path.getAttribute("fill") || "none") !== "none",
    };
  });
  const total = t + 0.3;
  penDot.style.background = firstPen;

  // Where a point of the page (in PDF points) is on screen, given how far
  // the page has scrolled inside the window.
  const pageToScreen = (pt, pan, box = paper.getBoundingClientRect()) => {
    const sheetH = (box.width * 385) / 595.28;
    return {
      x: box.left + (pt.x / 595.28) * box.width,
      y: box.top + ((pt.y - 205) / 385) * sheetH - pan * (sheetH - box.height),
    };
  };
  const panAt = (now) => ease(clamp((now - panStart) / (panEnd - panStart)));

  let penH = 30;
  const placePen = (x, y, lift, band) => {
    pen.style.transform = `translate(${x - lift * 5}px, ${y - penH / 2 - lift * 12}px) rotate(-38deg)`;
    pen.style.setProperty("--lift-x", `${3 + lift * 7}px`);
    pen.style.setProperty("--lift-y", `${8 + lift * 16}px`);
    pen.style.setProperty("--band", band);
  };

  // The demo at a moment `now` of its timeline; returns where the pen is.
  const drawDemo = (now) => {
    let current = null;
    let next = null;
    let at = null;
    for (const s of strokes) {
      const f = clamp((now - s.start) / (s.end - s.start));
      s.path.style.strokeDashoffset = s.length * (1 - f);
      if (s.filled) s.path.style.fillOpacity = f === 1 ? 0.2 : 0;
      if (now >= s.start) current = s;
      else if (!next) next = s;
      if (f > 0 && f < 1) {
        const p = s.path.getPointAtLength(s.length * f);
        at = { pt: { x: p.x, y: p.y }, lift: 0, color: s.color };
      }
    }
    if (!at) {
      if (!current) {
        at = { pt: next.from, lift: 1, color: next.color };
      } else if (!next) {
        at = { pt: current.to, lift: clamp((now - current.end) / 0.25), color: current.color };
      } else {
        // Between strokes: lifted, on the way to the next one.
        const g = clamp((now - current.end) / (next.start - current.end));
        const lift = Math.sin(Math.PI * g) * Math.min(1, (next.start - current.end) * 4);
        at = {
          pt: { x: current.to.x + (next.from.x - current.to.x) * ease(g), y: current.to.y + (next.from.y - current.to.y) * ease(g) },
          lift, color: g < 0.5 ? current.color : next.color,
        };
      }
    }
    const tool = current ? current.tool : "select";
    for (const [name, el] of Object.entries(tools)) el.classList.toggle("on", name === tool);
    if (current && current.tool === "pen") penDot.style.background = current.color;
    const step = current ? current.step : "shapes";
    for (const [name, li] of Object.entries(steps)) li.classList.toggle("on", name === step);
    const pan = panAt(now);
    const box = paper.getBoundingClientRect();
    sheet.style.transform = `translateY(${-pan * (box.width * 385 / 595.28 - box.height)}px)`;
    return { ...pageToScreen(at.pt, pan, box), lift: at.lift, color: at.color };
  };

  // The line down the page, through points worked out from where the
  // headings, the list and the switcher are; smoothed into curves.
  let line = null;
  const docBox = (el) => {
    const r = el.getBoundingClientRect();
    return { l: r.left + scrollX, t: r.top + scrollY, r: r.right + scrollX, b: r.bottom + scrollY, w: r.width, h: r.height };
  };
  const loop = (pts, cx, cy, r, from = 200, to = 560, n = 8) => {
    for (let i = 0; i <= n; i++) {
      const a = ((from + ((to - from) * i) / n) * Math.PI) / 180;
      pts.push({ x: cx + r * Math.cos(a), y: cy + r * 0.8 * Math.sin(a) });
    }
  };
  const underline = (pts, h) => {
    pts.push({ x: h.l - 26, y: h.t + h.h * 0.55 });
    pts.push({ x: h.l - 4, y: h.b + 10 });
    pts.push({ x: h.l + h.w * 0.5, y: h.b + 15 });
    pts.push({ x: h.r + 12, y: h.b + 7 });
  };
  const smooth = (pts) => {
    let d = `M${pts[0].x.toFixed(1)} ${pts[0].y.toFixed(1)}`;
    for (let i = 0; i < pts.length - 1; i++) {
      const p0 = pts[i - 1] || pts[i];
      const p1 = pts[i];
      const p2 = pts[i + 1];
      const p3 = pts[i + 2] || p2;
      const c1 = { x: p1.x + (p2.x - p0.x) / 6, y: p1.y + (p2.y - p0.y) / 6 };
      const c2 = { x: p2.x - (p3.x - p1.x) / 6, y: p2.y - (p3.y - p1.y) / 6 };
      d += `C${c1.x.toFixed(1)} ${c1.y.toFixed(1)} ${c2.x.toFixed(1)} ${c2.y.toFixed(1)} ${p2.x.toFixed(1)} ${p2.y.toFixed(1)}`;
    }
    return d;
  };
  const build = () => {
    line = null;
    trail.removeAttribute("d");
    penH = parseFloat(getComputedStyle(pen).height) || 30;
    if (!wide.matches) return;

    // Where the demo's last stroke ends once the window has scrolled on.
    const sBox = stage.getBoundingClientRect();
    const pBox = paper.getBoundingClientRect();
    const stageTop = demo.offsetTop + demo.offsetHeight - stage.offsetHeight;
    const last = pageToScreen(strokes[strokes.length - 1].to, 1, pBox);
    const start = { x: last.x + scrollX, y: stageTop + (last.y - sBox.top) };
    const windowBottom = stageTop + (demo.querySelector(".window").getBoundingClientRect().bottom - sBox.top);

    const pts = [start, { x: start.x + 40, y: start.y + 40 }, { x: start.x + 10, y: windowBottom + 80 }];
    const more = docBox(document.getElementById("more-title"));
    underline(pts, more);
    for (const f of document.querySelectorAll(".feature")) {
      const c = docBox(f.querySelector(".copy"));
      const s = docBox(f.querySelector(".shot"));
      const mid = (Math.max(c.r, c.l + 300) + s.l) / 2;
      pts.push({ x: mid, y: c.t - 10 });
      pts.push({ x: mid - 6, y: c.t + c.h * 0.6 });
      pts.push({ x: c.l + c.w * 0.6, y: c.b + 34 });
      loop(pts, c.l + c.w * 0.32, c.b + 58, 18);
      pts.push({ x: c.l + c.w * 0.2, y: c.b + 120 });
      pts.push({ x: mid, y: Math.min(s.b - 30, c.b + 230) });
    }
    const also = docBox(document.querySelector(".also"));
    const bx = also.l - 26;
    const bm = also.t + also.h / 2;
    pts.push({ x: bx + 4, y: also.t + 4 });
    pts.push({ x: bx - 10, y: also.t + 22 });
    pts.push({ x: bx - 10, y: bm - 20 });
    pts.push({ x: bx - 24, y: bm });
    pts.push({ x: bx - 10, y: bm + 20 });
    pts.push({ x: bx - 10, y: also.b - 22 });
    pts.push({ x: bx + 4, y: also.b - 4 });
    const install = docBox(document.getElementById("install-title"));
    pts.push({ x: install.l + install.w * 0.5, y: install.t - 60 });
    underline(pts, install);
    const sw = docBox(document.querySelector(".switcher"));
    const cx = sw.l + sw.w / 2;
    const cy = sw.t + sw.h / 2;
    const rx = sw.w / 2 + 22;
    const ry = sw.h / 2 + 16;
    for (const deg of [195, 240, 285, 330, 15, 60, 105, 150, 200, 222]) {
      const a = (deg * Math.PI) / 180;
      pts.push({ x: cx + rx * Math.cos(a), y: cy + ry * Math.sin(a) });
    }
    const questions = docBox(document.getElementById("questions-title"));
    pts.push({ x: install.l + install.w * 0.6, y: install.b + 140 });
    pts.push({ x: install.l + 20, y: questions.t - 70 });
    underline(pts, questions);
    const qx = questions.l + 40;
    const qy = questions.b + 150;
    pts.push({ x: qx - 24, y: qy - 52 });
    pts.push({ x: qx - 2, y: qy - 6 });
    pts.push({ x: qx + 15, y: qy + 15 });
    pts.push({ x: qx + 16, y: qy + 16 });
    pts.push({ x: qx + 36, y: qy - 16 });
    pts.push({ x: qx + 58, y: qy - 46 });

    trail.setAttribute("d", smooth(pts));
    const length = trail.getTotalLength();
    const step = 6;
    const n = Math.ceil(length / step);
    const reach = new Float32Array(n + 1);
    let high = -Infinity;
    for (let i = 0; i <= n; i++) {
      high = Math.max(high, trail.getPointAtLength(Math.min(length, i * step)).y);
      reach[i] = high;
    }
    trail.style.strokeDasharray = `${length} ${length}`;
    trail.style.strokeDashoffset = length;
    line = { length, step, n, reach };
  };

  // How far down the page the pen has got: everything above a line a bit
  // below the middle of the window is drawn, and on the last screen that
  // line moves down to the bottom so the pen finishes as the page does.
  const drawLine = () => {
    const bottom = document.documentElement.scrollHeight - innerHeight;
    const last = clamp((scrollY - (bottom - innerHeight)) / innerHeight);
    const target = scrollY + innerHeight * (0.62 + 0.38 * last);
    let lo = 0;
    let hi = line.n;
    if (line.reach[0] > target) hi = -1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (line.reach[mid] <= target) lo = mid;
      else hi = mid - 1;
    }
    const drawn = hi < 0 ? 0 : Math.min(line.length, lo * line.step);
    trail.style.strokeDashoffset = line.length - drawn;
    const p = trail.getPointAtLength(drawn);
    return { x: p.x - scrollX, y: p.y - scrollY, lift: 0, done: drawn >= line.length };
  };

  let queued = false;
  const update = () => {
    queued = false;
    const box = demo.getBoundingClientRect();
    const run = box.height - innerHeight;
    const p = run > 0 ? clamp(-box.top / run) : 1;
    let at;
    if (line && p >= 1) {
      drawDemo(total);
      at = { ...drawLine(), color: getComputedStyle(trail).stroke };
    } else {
      if (line) trail.style.strokeDashoffset = line.length;
      at = drawDemo(clamp((p - 0.03) / 0.85) * total);
    }
    placePen(at.x, at.y, at.lift, at.color);
    pen.classList.toggle("on", !at.done && at.y > -40 && at.y < innerHeight + 40);
  };
  const queue = () => {
    if (!queued) {
      queued = true;
      requestAnimationFrame(update);
    }
  };
  const rebuild = () => {
    build();
    queue();
  };
  rebuilders.push(rebuild);
  addEventListener("scroll", queue, { passive: true });
  let resizing;
  addEventListener("resize", () => {
    clearTimeout(resizing);
    resizing = setTimeout(rebuild, 150);
  });
  addEventListener("load", rebuild);
  if (document.fonts) document.fonts.ready.then(rebuild);
  for (const d of document.querySelectorAll("details")) d.addEventListener("toggle", rebuild);
  rebuild();
})();
