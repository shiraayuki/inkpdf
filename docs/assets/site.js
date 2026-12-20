// inkpdf's website. Two things: the demo window writes its ink as you
// scroll past it, stroke by stroke as it was written in inkpdf, and the
// install section shows one system at a time.
"use strict";

document.documentElement.classList.replace("no-js", "js");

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

// The demo.
(() => {
  const demo = document.querySelector(".demo");
  if (!demo || matchMedia("(prefers-reduced-motion: reduce)").matches) return;

  const tip = demo.querySelector(".tip");
  const tools = {};
  for (const t of demo.querySelectorAll(".tool[data-tool]")) tools[t.dataset.tool] = t;
  const penDot = tools.pen.querySelector(".dot");
  const steps = {};
  for (const li of demo.querySelectorAll(".steps li")) steps[li.dataset.step] = li;

  // How long each stroke takes, roughly at the pace it was written; a
  // short pause between strokes and a longer one when the tool changes.
  const pace = { shapes: 420, pen: 150, marker: 520 };
  let firstPen = null;
  let t = 0;
  let lastStep = null;
  const strokes = [...demo.querySelectorAll(".ink")].map((path) => {
    const tool = path.dataset.tool;
    const color = path.dataset.color;
    if (tool === "pen" && !firstPen) firstPen = color;
    const step = tool === "pen" ? (color === firstPen ? "pen-1" : "pen-2") : tool;
    t += step === lastStep ? 0.07 : lastStep ? 0.7 : 0;
    lastStep = step;
    const length = path.getTotalLength();
    const start = t;
    t += Math.max(0.05, length / pace[tool]);
    path.style.strokeDasharray = `${length} ${length}`;
    path.style.strokeDashoffset = length;
    return { path, tool, color, step, length, start, end: t, filled: path.getAttribute("fill") !== null && path.getAttribute("fill") !== "none" };
  });
  const total = t;
  penDot.style.background = firstPen;

  let shown = -1;
  const draw = (now) => {
    let current = null;
    let drawing = null;
    for (const s of strokes) {
      const f = Math.min(1, Math.max(0, (now - s.start) / (s.end - s.start)));
      s.path.style.strokeDashoffset = s.length * (1 - f);
      if (s.filled) s.path.style.fillOpacity = f === 1 ? 0.2 : 0;
      if (now >= s.start) current = s;
      if (f > 0 && f < 1) drawing = { s, f };
    }
    const tool = current ? current.tool : "select";
    for (const [name, el] of Object.entries(tools)) el.classList.toggle("on", name === tool);
    if (current && current.tool === "pen") penDot.style.background = current.color;
    const step = current ? current.step : "shapes";
    for (const [name, li] of Object.entries(steps)) li.classList.toggle("on", name === step);
    if (drawing) {
      const p = drawing.s.path.getPointAtLength(drawing.s.length * drawing.f);
      tip.setAttribute("cx", p.x);
      tip.setAttribute("cy", p.y);
      tip.style.stroke = drawing.s.color;
      tip.classList.add("on");
    } else {
      tip.classList.remove("on");
    }
  };

  // Scroll position to time: the window holds still while its section
  // scrolls by; the ink starts a little in and is done before the end.
  let queued = false;
  const update = () => {
    queued = false;
    const box = demo.getBoundingClientRect();
    const run = box.height - innerHeight;
    const p = run > 0 ? Math.min(1, Math.max(0, -box.top / run)) : 1;
    const now = Math.min(1, Math.max(0, (p - 0.04) / 0.84)) * total;
    if (now !== shown) {
      shown = now;
      draw(now);
    }
  };
  const queue = () => {
    if (!queued) {
      queued = true;
      requestAnimationFrame(update);
    }
  };
  addEventListener("scroll", queue, { passive: true });
  addEventListener("resize", queue);
  update();
})();
