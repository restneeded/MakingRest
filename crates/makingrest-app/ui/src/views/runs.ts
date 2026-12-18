import { api, RunSummary } from "../api";
import { h, clear, status, short, when, errorText, count, costText } from "../dom";
import type { App } from "../main";

type Filter = "all" | "active" | "attention" | "done";
const ATTENTION = ["stuck", "failed", "stopped", "interrupted", "not ended"];

/** Tokens burned, with how full the conversation is underneath. A run that handed work
 *  to an executor counts both models. */
function tokenCell(r: RunSummary): HTMLElement {
  const t = r.tokens;
  if (!t || !t.totals.requests) return h("td", h("span.mute", "none yet"));
  const roles = r.roles && r.roles.length > 1 ? r.roles : null;
  const all = roles
    ? roles.reduce((a, x) => ({
      input: a.input + x.totals.input, output: a.output + x.totals.output, cached: a.cached + x.totals.cached,
      requests: a.requests + x.totals.requests, cost_micros: a.cost_micros + (x.totals.cost_micros ?? 0),
      unpriced: a.unpriced + (x.totals.unpriced ?? x.totals.requests),
    }), { input: 0, output: 0, cached: 0, requests: 0, cost_micros: 0, unpriced: 0 })
    : t.totals;
  const cost = costText(all);
  const limit = t.context_limit || t.compact_at || 0;
  const full = limit ? ` \u00b7 ${Math.min(100, Math.round((t.context_tokens * 100) / limit))}% full` : "";
  const split = roles ? "\n" + roles.map((x) => `${x.role} ${x.model}: ${(x.totals.input + x.totals.output).toLocaleString()}`).join("\n") : "";
  return h("td", { title: `${all.input.toLocaleString()} in, ${all.output.toLocaleString()} out, ${all.cached.toLocaleString()} cached${split}` },
    count(all.input + all.output), cost ? h("span.cost", ` · ${cost}`) : null, h("span.sub", `${count(t.context_tokens)} in window${full}`));
}

/** Tokens of memory text put in front of the model. */
function memoryCell(r: RunSummary): HTMLElement {
  const m = r.tokens?.memory;
  const total = m ? m.start + m.step + m.stuck + m.compaction + m.pull : 0;
  if (!total) return h("td", h("span.mute", "none"));
  return h("td", { title: `${m.injections} injections` }, count(total));
}

export function runsView(app: App): HTMLElement {
  const page = h("div.page");
  const tabs = h("div.tabs");
  const table = h("div.card");
  let runs: RunSummary[] = [];
  let filter: Filter = "all";
  let timer = 0;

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
      h("thead", h("tr", h("th", "Goal"), h("th", "Model"), h("th", "Checks"), h("th", "Steps"), h("th", "Tokens"), h("th", "Memory"), h("th", "Status"))),
      h("tbody", shown.map((r) => h("tr.click", { onclick: () => app.go({ view: "run", id: r.id }) },
        h("td.goal-cell", short(r.goal || "Untitled run", 140), h("span.sub", `${when(r.started_ms)} \u00b7 ${r.id}`)),
        h("td.mono", { style: "color:var(--ink-3)", title: r.executor ? `plans with ${r.model}, hands the work to ${r.executor}` : r.model },
          short(r.model, 40), r.executor ? h("span.sub", `→ ${short(r.executor, 40)}`) : null),
        h("td", r.checks_total ? `${r.checks_passed} / ${r.checks_total}` : h("span.mute", "none")),
        h("td", String(r.steps)),
        tokenCell(r),
        memoryCell(r),
        h("td", status(isActive(r) ? "running" : r.status), r.resumable && !isActive(r) && r.status !== "finished" && r.status !== "verified" ? h("span.sub", "can resume") : null))))));
  }

  async function load() {
    try {
      runs = await api.runs();
      render();
    } catch (e) {
      clear(table, h("div.notice.err", errorText(e)));
    }
    timer = window.setTimeout(load, 4000);
  }

  clear(page,
    h("header.head",
      h("div", h("div.label", "History"), h("h1", "Runs"),
        h("p.lede", `Every run's log lives in ${app.overview.state_dir}\\runs. Stopped, stuck, and interrupted runs can be resumed.`)),
      h("div.head-actions", h("button.btn.btn-dark", { onclick: () => app.go({ view: "new" }) }, "New run"))),
    tabs, table);
  app.onLeave(() => clearTimeout(timer));
  load();
  return page;
}
