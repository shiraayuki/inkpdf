// Turns the install guide's panels into tabs. Without JavaScript the panels
// simply follow each other, so nothing here is needed to read the page.
(function () {
  "use strict";
  var box = document.querySelector("[data-tabs]");
  if (!box) return;
  var panels = Array.prototype.slice.call(box.querySelectorAll(".panel[data-tab]"));
  if (panels.length < 2) return;

  var list = document.createElement("div");
  list.className = "tablist";
  list.setAttribute("role", "tablist");
  list.setAttribute("aria-label", "Platform");

  var tabs = panels.map(function (panel, i) {
    var tab = document.createElement("button");
    tab.type = "button";
    tab.id = "tab-" + panel.id;
    tab.textContent = panel.getAttribute("data-tab");
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-controls", panel.id);
    panel.setAttribute("role", "tabpanel");
    panel.setAttribute("aria-labelledby", tab.id);
    panel.setAttribute("tabindex", "0");
    tab.addEventListener("click", function () { select(i, true); });
    tab.addEventListener("keydown", function (e) {
      var to = null;
      if (e.key === "ArrowRight") to = (i + 1) % tabs.length;
      else if (e.key === "ArrowLeft") to = (i - 1 + tabs.length) % tabs.length;
      else if (e.key === "Home") to = 0;
      else if (e.key === "End") to = tabs.length - 1;
      if (to === null) return;
      e.preventDefault();
      select(to, true);
      tabs[to].focus();
    });
    list.appendChild(tab);
    return tab;
  });
  box.insertBefore(list, box.firstChild);

  function select(index, remember) {
    tabs.forEach(function (tab, i) {
      var on = i === index;
      tab.setAttribute("aria-selected", on ? "true" : "false");
      tab.tabIndex = on ? 0 : -1;
      panels[i].hidden = !on;
    });
    if (remember && history.replaceState) {
      history.replaceState(null, "", "#" + panels[index].id);
    }
  }

  // Which tab to show: the one the address points at, else a guess from the system.
  function fromHash() {
    var id = decodeURIComponent(location.hash.slice(1));
    for (var i = 0; i < panels.length; i++) if (panels[i].id === id) return i;
    return -1;
  }
  var start = fromHash();
  if (start < 0) start = /Linux|X11/.test(navigator.userAgent) && !/Android/.test(navigator.userAgent) ? 1 : 0;
  select(start, false);

  // Links to a panel (e.g. "Get it for Linux") open its tab and scroll to the guide.
  window.addEventListener("hashchange", function () {
    var i = fromHash();
    if (i < 0) return;
    select(i, false);
    box.scrollIntoView({ block: "start" });
  });
  if (fromHash() >= 0) box.scrollIntoView({ block: "start" });
})();
