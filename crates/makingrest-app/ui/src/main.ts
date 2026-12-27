if (import.meta.env.DEV && new URLSearchParams(location.search).has("mock")) await import("./mock-tauri");

import "@fontsource/instrument-serif/latin-400.css";
import "@fontsource/instrument-serif/latin-400-italic.css";
import "./style.css";
import { api, Overview, RunSummary } from "./api";
import { h, clear, status, short, toast, applyDisplay } from "./dom";
import { runTitle } from "./run-state.ts";
import { newRunView } from "./views/new-run";
import { runView } from "./views/run";
import { runsView } from "./views/runs";
import { memoryView } from "./views/memory";
import { menuBuilderView } from "./views/menu-builder";
import { openOnboarding } from "./views/onboarding";
import { settingsView } from "./views/settings";
import { announceUpdate } from "./views/update";

export type Route = { view: "new" } | { view: "runs" } | { view: "run"; id: string } | { view: "memory" } | { view: "menus" } | { view: "settings" };

export interface App {
  overview: Overview;
  go(route: Route): void;
  refreshSide(): void;
  /** Reopens first-run setup. */
  showOnboarding(): void;
  /** Called by a view to register work to undo when the view is left, such as a poll timer. */
  onLeave(fn: () => void): void;
  /** Return false to keep the current view, for example while edits are unsaved. */
  beforeLeave(fn: () => boolean): void;
}

const root = document.getElementById("app")!;
const theme = localStorage.getItem("theme") || "dark";
document.documentElement.dataset.theme = theme;
applyDisplay();


const NAV: [Route["view"], string][] = [
  ["new", "New run"],
  ["runs", "Runs"],
  ["memory", "Memory"],
  ["menus", "Menus"],
  ["settings", "Settings"],
];

async function boot() {
  let overview: Overview;
  try {
    overview = await api.overview();
  } catch (e) {
    clear(root, h("div.page", h("div.notice.err", `MakingRest could not start: ${e}`)));
    return;
  }
  const nav = h("nav.nav");
  const live = h("div.side-live");
  const themeBtn = h("button.theme-toggle", { onclick: toggleTheme }, theme === "dark" ? "Light" : "Dark");
  const side = h("aside.side",
    h("div.brand", h("div.brand-mark", "Making", h("em", "Rest"))),
    nav,
    live,
    h("div.side-foot",
      h("div.row", h("span.label", `v${overview.version}`), themeBtn),
      overview.cli ? null : h("div.notice.err", "The makingrest CLI was not found. Runs cannot start."),
    ),
  );
  const main = h("main.main");
  clear(root, h("div.shell", side, main));

  let leave: (() => void)[] = [];
  let beforeLeave: (() => boolean)[] = [];
  let current: Route = { view: "new" };

  function toggleTheme() {
    const next = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
    document.documentElement.dataset.theme = next;
    localStorage.setItem("theme", next);
    themeBtn.textContent = next === "dark" ? "Light" : "Dark";
  }

  function renderNav() {
    clear(nav, NAV.map(([view, label]) => {
      const on = current.view === view || (current.view === "run" && view === "runs");
      return h(`button${on ? ".on" : ""}`, { onclick: () => app.go({ view } as Route) }, label);
    }));
  }

  // Two reads can end out of order; an older one does not replace what a newer one drew.
  let sideAsked = 0;
  let sideShown = 0;
  async function refreshSide() {
    const asked = ++sideAsked;
    let runs: RunSummary[] = [];
    try { runs = await api.activeRuns(); } catch { /* the list is a convenience */ }
    if (asked < sideShown) return;
    sideShown = asked;
    const active = runs.filter((r) => r.live || r.status === "running").slice(0, 4);
    if (!active.length) { clear(live); return; }
    clear(live, h("div.label", "Running now"), active.map((r) =>
      h("button.run-chip", { title: short(runTitle(r), 300), onclick: () => app.go({ view: "run", id: r.id }) },
        h("span.g", short(runTitle(r), 60)), status("running"))));
  }

  const app: App = {
    overview,
    go(route) {
      if (!beforeLeave.every((fn) => fn())) return;
      beforeLeave = [];
      leave.forEach((fn) => fn());
      leave = [];
      current = route;
      renderNav();
      main.scrollTop = 0;
      const page = (() => {
        switch (route.view) {
          case "new": return newRunView(app);
          case "runs": return runsView(app);
          case "run": return runView(app, route.id);
          case "memory": return memoryView(app);
          case "menus": return menuBuilderView(app);
          case "settings": return settingsView(app);
        }
      })();
      clear(main, page);
    },
    refreshSide,
    showOnboarding() { openOnboarding(app); },
    onLeave(fn) { leave.push(fn); },
    beforeLeave(fn) { beforeLeave.push(fn); },
  };

  window.addEventListener("unhandledrejection", (e) => toast(String(e.reason), true));
  app.go({ view: "new" });
  if (localStorage.getItem("makingrest.onboarding") !== "1") openOnboarding(app);
  void api.updateStatus().then((update) => {
    if (!announceUpdate(update)) return;
    sessionStorage.setItem("settings-tab", "system");
    app.go({ view: "settings" });
  }).catch(() => { /* the card in Settings tells */ });
  refreshSide();
  // A hidden window has nobody to show the counts to; it catches up when shown again.
  setInterval(() => { if (!document.hidden) refreshSide(); }, 5000);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) refreshSide(); });
}

boot();
