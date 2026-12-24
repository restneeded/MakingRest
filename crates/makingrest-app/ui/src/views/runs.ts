import { api, RunSummary } from "../api";
import { h, clear, status, short, when, errorText, toast } from "../dom";
import { runLabel, spentLimits } from "../run-state.ts";
import type { App } from "../main";

type Filter = "all" | "active" | "attention" | "done";
const ATTENTION = ["needs_review", "stuck", "failed", "stopped", "interrupted", "not ended"];

/** What a run that is not done needs to go on. */
function resumeNote(r: RunSummary): string {
  const spent = spentLimits(r);
  return spent.steps ? "needs a new step limit" : spent.time ? "needs a new time limit" : "can resume";
}

export function runsView(app: App): HTMLElement {
  const page = h("div.page");
  const tabs = h("div.tabs");
  const table = h("div.card");
  let runs: RunSummary[] = [];
  let filter: Filter = "all";
  let timer = 0;
  let lastKey = "";

  const isActive = (r: RunSummary) => r.live || r.status === "running";
  const pick: Record<Filter, (r: RunSummary) => boolean> = {
    all: () => true,
    active: isActive,
    attention: (r) => !isActive(r) && ATTENTION.includes(r.status),
    done: (r) => r.status === "verified" || r.status === "finished",
  };

  function render() {
    const names: [Filter, string][] = [["all", "All"], ["active", "Running"], ["attention", "Needs a look"], ["done", "Done"]];
    clear(tabs, names.map(([f, label]) =>
      h(`button${filter === f ? ".on" : ""}`, { onclick: () => { filter = f; render(); } }, label, h("span.count", String(runs.filter(pick[f]).length)))));
    const shown = runs.filter(pick[filter]);
    if (!shown.length) {
      clear(table, h("div.empty", h("div.big", runs.length ? "Nothing here" : "No runs yet"),
        runs.length ? "Try another tab." : h("button.btn.btn-dark", { style: "margin-top:calc(14px * var(--space))", onclick: () => app.go({ view: "new" }) }, "Start a run")));
      return;
    }
    clear(table, h("table.list",
      h("thead", h("tr", h("th", "Goal"), h("th", "Checks"), h("th", "Steps"), h("th", "Status"), h("th", { style: "width:1%" }))),
      h("tbody", shown.map((r) => h("tr.click", { onclick: () => app.go({ view: "run", id: r.id }) },
        h("td.goal-cell", short(r.goal || "Untitled run", 140), h("span.sub", `${when(r.started_ms)} \u00b7 ${r.id}`)),
        h("td", r.checks_total ? `${r.checks_passed} / ${r.checks_total}` : h("span.mute", "—")),
        h("td", String(r.steps)),
        h("td", status(isActive(r) ? "running" : r.status, runLabel(r)), r.resumable && !isActive(r) && r.status !== "finished" && r.status !== "verified" ? h("span.sub", resumeNote(r)) : null),
        h("td.actions", h("button.btn.btn-quiet.btn-small.row-delete", {
          type: "button",
          disabled: isActive(r),
          title: isActive(r) ? "Stop the run first" : "Delete this run and its folder; memory stays",
          onclick: (e: Event) => { e.stopPropagation(); void removeRun(r); },
        }, "Delete")))))));
  }

  async function removeRun(r: RunSummary) {
    if (isActive(r)) return;
    const name = short(r.goal || "Untitled run", 80);
    if (!window.confirm(`Delete run "${name}"? This removes its run folder, executor folders, and task rows; memory stays.`)) return;
    try {
      await api.deleteRun(r.id);
      toast("Run deleted");
      runs = runs.filter((x) => x.id !== r.id);
      render();
      app.refreshSide();
    } catch (e) {
      toast(errorText(e), true);
    }
  }

  async function clearStopped() {
    const stopped = runs.filter((r) => !isActive(r));
    if (!stopped.length) { toast("No stopped runs to clear"); return; }
    if (!window.confirm(`Delete ${stopped.length} stopped run${stopped.length === 1 ? "" : "s"}? Their run folders, executor folders, and task rows are removed; memory stays.`)) return;
    try {
      const out = await api.clearRuns();
      const n = out.removed.length;
      toast(n
        ? `Cleared ${n} run${n === 1 ? "" : "s"}${out.running.length ? `, skipped ${out.running.length} running` : ""}`
        : "No runs were cleared");
      await load();
      app.refreshSide();
    } catch (e) {
      toast(errorText(e), true);
    }
  }

  async function load() {
    clearTimeout(timer);
    if (document.hidden) {
      timer = window.setTimeout(load, 4000);
      return;
    }
    try {
      const next = await api.runs();
      const key = JSON.stringify(next.map((r) => [r.id, r.status, r.end, r.live, r.steps, r.max_steps, r.checks_passed, r.resumable]));
      if (key !== lastKey) {
        runs = next;
        lastKey = key;
        render();
      }
    } catch (e) {
      // The next list that loads replaces the error, even when no run changed.
      lastKey = "";
      clear(table, h("div.notice.err", errorText(e)));
    }
    timer = window.setTimeout(load, 4000);
  }

  clear(page,
    h("header.head",
      h("div", h("h1", "Runs")),
      h("div.head-actions",
        h("button.btn.btn-line", { type: "button", onclick: () => void clearStopped() }, "Clear runs"),
        h("button.btn.btn-dark", { onclick: () => app.go({ view: "new" }) }, "New run"))),
    tabs, table);
  app.onLeave(() => clearTimeout(timer));
  load();
  return page;
}
