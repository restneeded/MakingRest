import { api, Memory, MemoryOp, MemoryProject, ProjectCard, RunMemory, RunSummary } from "../api";
import { h, clear, status, when, ago, toast, errorText, short } from "../dom";
import type { App } from "../main";

type Tab = "project" | "global" | "run" | "review";

const SECTION_NAMES: Record<string, string> = {
  commands: "Commands",
  layout: "Layout",
  conventions: "Conventions",
  gotchas_and_decisions: "Gotchas and decisions",
  global_preferences: "Your preferences",
};

const ORIGIN_NAMES: Record<string, string> = {
  runtime_failure: "a failure", no_effect: "a step with no effect", self_admission: "the model's own admission",
  user_correction: "your correction", revert: "a revert", win_fix: "a fix that held", win_check: "a check that passed",
  command_found: "a command that worked", scan: "the project scan", note: "a note", decision: "a decision",
  import: "an import", legacy: "an older version",
};

/** Kind, trigger and action, confidence, evidence, track record, last use, origin, and cost. */
function memRow(m: Memory, on: boolean, pick: () => void): HTMLElement {
  return h(`div.mem-item${on ? ".on" : ""}`, { onclick: pick },
    h("div.top",
      h("span", { style: "display:flex;gap:calc(8px * var(--space));align-items:center" },
        h("span.chip", m.kind), m.pinned ? h("span.chip", "pinned") : null, h("span.label", `m${m.id}`)),
      h("span", { style: "display:flex;gap:calc(10px * var(--space));align-items:center" },
        h("span.bar", { title: `${Math.round(m.confidence * 100)}% confident` }, h("i", { style: `width:${Math.round(m.confidence * 100)}%` })),
        m.status !== "active" ? status(m.status) : null)),
    m.context ? h("div.mute", { style: "font-size:calc(12.5px * var(--text))" }, `When ${short(m.context, 140)}`) : null,
    h("div.n", m.note || "(no note)"),
    h("div.mem-meta",
      h("span", `${m.confirmations} confirmed in ${m.distinct_runs} ${m.distinct_runs === 1 ? "run" : "runs"}`),
      h("span", `helped ${m.helped}, misled ${m.misled}`),
      h("span", m.last_used_ms ? `used ${ago(m.last_used_ms)}` : "never used"),
      h("span", `from ${ORIGIN_NAMES[m.origin] || m.origin}`),
      h("span", `${m.tokens} tokens`)));
}

export function memoryView(_app: App): HTMLElement {
  const page = h("div.page");
  const tabs = h("div.tabs");
  const bar = h("div.filters");
  const list = h("div.card");
  const detail = h("div.stack");
  let tab: Tab = "project";
  let all: Memory[] = [];
  let projects: MemoryProject[] = [];
  let projectId = "";
  let runs: RunSummary[] = [];
  let runId = "";
  let runWritten: Memory[] = [];
  let reviewCount = 0;
  let query = "";
  let inactive = false;
  let selected: number | null = null;

  const scopeOptions = () => [h("option", { value: "global" }, "Global, every project"),
    projects.map((p) => h("option", { value: p.id }, `Project ${p.name}`))];

  function matches(m: Memory) {
    if (!query) return true;
    const q = query.toLowerCase();
    return [m.note, m.context, m.error || "", m.scope, `m${m.id}`].some((s) => s.toLowerCase().includes(q));
  }

  function inTab(): Memory[] {
    if (tab === "project") return all.filter((m) => m.project_id === projectId);
    if (tab === "global") return all.filter((m) => m.scope === "global");
    if (tab === "run") return runWritten;
    return [];
  }

  function renderTabs() {
    const names: [Tab, string, number | null][] = [
      ["project", "Project", null], ["global", "Global", all.filter((m) => m.scope === "global").length],
      ["run", "This run", null], ["review", "Needs a look", reviewCount]];
    clear(tabs, names.map(([t, label, n]) => h(`button${tab === t ? ".on" : ""}`, { onclick: () => { tab = t; selected = null; show(); } },
      label, n !== null ? h("span.count", String(n)) : null)));
  }

  function renderBar() {
    const search = h("input", { type: "text", value: query, placeholder: "Search notes and triggers", oninput: (e: Event) => { query = (e.target as HTMLInputElement).value; renderList(); } });
    const retired = h("label.switch", h("input", { type: "checkbox", checked: inactive, onchange: (e: Event) => { inactive = (e.target as HTMLInputElement).checked; load(); } }), h("span", "Show retired"));
    if (tab === "project") {
      const picker = h("select", { onchange: (e: Event) => { projectId = (e.target as HTMLSelectElement).value; selected = null; show(); } },
        projects.length ? projects.map((p) => h("option", { value: p.id }, `${p.name} (${p.records})`)) : h("option", { value: "" }, "No projects yet")) as HTMLSelectElement;
      picker.value = projectId;
      clear(bar, picker, search, retired,
        projectId ? h("button.btn.btn-line", { onclick: () => { selected = null; renderList(); cardEditor(); } }, "Project card") : null);
    } else if (tab === "run") {
      const picker = h("select", { onchange: (e: Event) => { runId = (e.target as HTMLSelectElement).value; show(); } },
        runs.length ? runs.map((r) => h("option", { value: r.id }, `${short(r.goal || "Untitled run", 70)} · ${when(r.started_ms)}`)) : h("option", { value: "" }, "No runs yet")) as HTMLSelectElement;
      picker.value = runId;
      clear(bar, picker);
    } else if (tab === "global") {
      clear(bar, search, retired);
    } else {
      clear(bar);
    }
  }

  function renderList() {
    if (tab === "review") return;
    const shown = inTab().filter(matches);
    if (!shown.length) {
      clear(list, h("div.empty", h("div.big", inTab().length ? "No matches" : "Nothing here yet"),
        tab === "run" ? "This run wrote nothing to memory." : "Runs write lessons and facts here as they go, and you can add your own."));
      return;
    }
    clear(list, shown.map((m) => memRow(m, m.id === selected, () => { selected = m.id; renderList(); renderDetail(m); })));
  }

  async function act(work: () => Promise<unknown>, done: string) {
    try {
      const said = await work();
      toast(typeof said === "string" && said ? said : done);
      await load();
    } catch (e) { toast(errorText(e), true); }
  }

  function op(m: Memory, which: MemoryOp, label: string, confirmText?: string) {
    return h("button.btn.btn-quiet", { onclick: () => {
      if (confirmText && !window.confirm(confirmText)) return;
      if (which === "purge") selected = null;
      act(() => api.memoryUpdate(m.id, which), "Done");
    } }, label);
  }

  function editForm(m: Memory, box: HTMLElement) {
    const trigger = h("input", { type: "text", value: m.context, placeholder: "When this applies" }) as HTMLInputElement;
    const action = h("textarea", { rows: "3" }, m.note) as HTMLTextAreaElement;
    clear(box, h("div.stack", { style: "gap:calc(10px * var(--space))" },
      h("div.hint", "Your edit is checked for secrets again and saved as your note at 80% confidence."),
      trigger, action,
      h("div", { style: "display:flex;gap:calc(8px * var(--space))" },
        h("button.btn.btn-dark", { onclick: () => act(() => api.memoryEdit(m.id, trigger.value, action.value), "Saved your edit") }, "Save"),
        h("button.btn.btn-quiet", { onclick: () => clear(box) }, "Cancel"))));
  }

  function moveForm(m: Memory, box: HTMLElement) {
    const to = h("select", scopeOptions()) as HTMLSelectElement;
    to.value = m.project_id || "global";
    clear(box, h("div", { style: "display:flex;gap:calc(8px * var(--space));align-items:center" }, to,
      h("button.btn.btn-dark", { onclick: () => act(() => api.memoryScope(m.id, to.value), "Moved") }, "Move"),
      h("button.btn.btn-quiet", { onclick: () => clear(box) }, "Cancel")));
  }

  function mergeForm(m: Memory, box: HTMLElement) {
    const other = h("input", { type: "number", min: "1", placeholder: "Number of the other note" }) as HTMLInputElement;
    clear(box, h("div.stack", { style: "gap:calc(8px * var(--space))" },
      h("div.hint", `The other note is folded into m${m.id} and marked as replaced by it.`),
      h("div", { style: "display:flex;gap:calc(8px * var(--space));align-items:center" }, other,
        h("button.btn.btn-dark", { onclick: () => {
          const n = parseInt(other.value);
          if (!Number.isFinite(n)) { toast("Type the other note's number", true); return; }
          act(() => api.memoryMerge(m.id, n), "Merged");
        } }, "Merge"),
        h("button.btn.btn-quiet", { onclick: () => clear(box) }, "Cancel"))));
  }

  async function renderDetail(m: Memory) {
    const hist = h("div", h("div.empty", "Loading history…"));
    const formBox = h("div");
    const live = m.status === "active" || m.status === "flagged";
    clear(detail, h("div.card",
      h("div.card-head", h("h3", `${m.kind[0].toUpperCase()}${m.kind.slice(1)} m${m.id}`), status(m.status)),
      h("div.card-pad", h("div.stack", { style: "gap:calc(16px * var(--space))" },
        m.context ? h("div.mute", `When ${m.context}`) : null,
        h("div", { style: "font-family:var(--ser);font-size:calc(21px * var(--text));line-height:1.35" }, m.note || "(no note)"),
        h("div.mem-actions",
          op(m, m.pinned ? "unpin" : "pin", m.pinned ? "Unpin" : "Pin"),
          h("button.btn.btn-quiet", { onclick: () => editForm(m, formBox) }, "Edit"),
          h("button.btn.btn-quiet", { onclick: () => moveForm(m, formBox) }, "Change scope"),
          h("button.btn.btn-quiet", { onclick: () => mergeForm(m, formBox) }, "Merge"),
          live ? op(m, "retire", "Retire") : op(m, "restore", "Restore"),
          op(m, "delete", "Delete", `Delete m${m.id}? It is retired and will not be captured again from a later run.`),
          op(m, "purge", "Purge", `Purge m${m.id} for good? Its text, evidence, and history are removed and cannot be brought back. Only a tombstone is kept so it is not captured again.`)),
        formBox,
        h("dl.kv",
          m.why ? [h("dt", "Why"), h("dd", m.why)] : null,
          m.error ? [h("dt", "Error"), h("dd.mono", m.error)] : null,
          m.attempted_fix ? [h("dt", "Tried"), h("dd", m.attempted_fix)] : null,
          h("dt", "Confidence"), h("dd", `${Math.round(m.confidence * 100)}% · ${m.confirmations} confirmed, ${m.contradictions} contradicted`),
          h("dt", "Track record"), h("dd", `shown ${m.shown}, helped ${m.helped}, misled ${m.misled}`),
          h("dt", "Scope"), h("dd", m.scope),
          m.topic ? [h("dt", "Topic"), h("dd", m.topic)] : null,
          m.slot ? [h("dt", "Slot"), h("dd.mono", m.slot)] : null,
          m.paths.length ? [h("dt", "Paths"), h("dd.mono", m.paths.join(", "))] : null,
          h("dt", "Came from"), h("dd", `${ORIGIN_NAMES[m.origin] || m.origin}, written by ${m.source}`),
          h("dt", "Cost"), h("dd", `${m.tokens} tokens when shown`),
          m.linked.length ? [h("dt", "Linked"), h("dd", m.linked.map((l) => `m${l}`).join(" "))] : null,
          h("dt", "Written"), h("dd", when(m.created_ms)),
          h("dt", "Last used"), h("dd", m.last_used_ms ? when(m.last_used_ms) : "never")))),
      h("div.card-head", { style: "border-top:1px solid var(--line)" }, h("h3", "History")),
      hist));
    try {
      const entries = await api.history(m.id);
      clear(hist, entries.length ? entries.map((e) => h("div.note", h("div.k", h("span.label", e.change.replace(/_/g, " ")), h("span.mute", { style: "font-size:calc(12.5px * var(--text))" }, when(e.at_ms))), h("div", e.reason)))
        : h("div.empty", "No changes yet."));
    } catch (e) {
      clear(hist, h("div.notice.err", errorText(e)));
    }
  }

  async function cardEditor() {
    clear(detail, h("div.card", h("div.empty", "Loading the card…")));
    let card: ProjectCard;
    try { card = await api.memoryCard(projectId); } catch (e) { clear(detail, h("div.notice.err", errorText(e))); return; }
    const layout = card.layout.map((s) => ({ ...s }));
    let unused = [...card.unused];
    const sections = h("div.stack", { style: "gap:calc(6px * var(--space))" });
    const total = h("span.hint");
    const renderLayout = () => {
      const sum = layout.reduce((n, s) => n + s.quota, 0);
      total.textContent = `Quotas add up to ${sum} of ${card.limit} tokens.`;
      clear(sections,
        layout.map((s, i) => h("div.card-sec",
          h("span", SECTION_NAMES[s.section] || s.section),
          h("input", { type: "number", min: "0", max: String(card.limit), value: String(s.quota), oninput: (e: Event) => { s.quota = Math.max(0, parseInt((e.target as HTMLInputElement).value) || 0); renderLayout(); } }),
          h("button.btn.btn-quiet", { disabled: i === 0, onclick: () => { [layout[i - 1], layout[i]] = [layout[i], layout[i - 1]]; renderLayout(); } }, "Up"),
          h("button.btn.btn-quiet", { disabled: i === layout.length - 1, onclick: () => { [layout[i + 1], layout[i]] = [layout[i], layout[i + 1]]; renderLayout(); } }, "Down"),
          h("button.btn.btn-quiet", { onclick: () => { unused.push(s.section); layout.splice(i, 1); renderLayout(); } }, "Remove"))),
        unused.length ? h("div", { style: "display:flex;gap:calc(6px * var(--space));flex-wrap:wrap" }, unused.map((u) =>
          h("button.btn.btn-quiet", { onclick: () => { layout.push({ section: u, quota: 60 }); unused = unused.filter((x) => x !== u); renderLayout(); } }, `+ ${SECTION_NAMES[u] || u}`))) : null);
    };
    renderLayout();
    clear(detail, h("div.card",
      h("div.card-head", h("h3", "Project card"), h("span.label", `${card.tokens} of ${card.limit} tokens`)),
      h("div.card-pad", h("div.stack", { style: "gap:calc(14px * var(--space))" },
        h("div.hint", "This exact text goes into the system message of every run in this project."),
        card.text ? h("pre.card-text", card.text) : h("div.empty", "The card is empty. A scan or a few runs will fill it."),
        card.rows.length ? h("div", card.rows.map((r) => h("div.card-sec",
          h("span", short(r.note, 90)), h("span.mute", `${r.tokens} tokens`),
          h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryUpdate(r.id, r.pinned ? "unpin" : "pin"), "Done").then(cardEditor) }, r.pinned ? "Unpin" : "Pin")))) : null,
        h("div.section-title", h("h2", { style: "font-size:calc(18px * var(--text))" }, "Sections and quotas")),
        sections, total,
        h("div", { style: "display:flex;gap:calc(8px * var(--space))" },
          h("button.btn.btn-dark", { onclick: async () => {
            try { card = await api.memorySaveLayout(projectId, layout); toast("Saved the card layout"); cardEditor(); } catch (e) { toast(errorText(e), true); }
          } }, "Save layout"),
          h("button.btn.btn-line", { onclick: async () => {
            try { toast(await api.memoryRescan(projectId)); await load(); cardEditor(); } catch (e) { toast(errorText(e), true); }
          } }, "Rescan the project"))))));
  }

  async function renderReview() {
    clear(list, h("div.empty", "Loading…"));
    try {
      const r = await api.memoryReview();
      reviewCount = r.flagged.length + r.proposals.length + r.contradicted.length + r.misled.length + r.changed_imports.length;
      renderTabs();
      const group = (title: string, help: string, items: HTMLElement[]) => items.length
        ? [h("div.card-head", h("h3", title), h("span.label", String(items.length))), h("div.hint", { style: "padding:calc(8px * var(--space)) 18px" }, help), items] : [];
      const rows = (ms: Memory[]) => ms.map((m) => memRow(m, m.id === selected, () => { selected = m.id; renderDetail(m); }));
      const parts = [
        ...group("Proposed for every project", "These held up in more than one place. Apply makes them global, with project names taken out.",
          r.proposals.map((p) => h("div.note", h("div", p.text), h("div.mute", { style: "font-size:calc(12.5px * var(--text))" }, `m${p.record.id} · ${p.record.scope}`),
            h("div.mem-actions",
              h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryProposal(p.record.id, true), "Made global").then(renderReview) }, "Apply"),
              h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryProposal(p.record.id, false), "Dismissed").then(renderReview) }, "Dismiss"))))),
        ...group("Flagged", "Unsure notes. Runs see them marked with a question mark.", rows(r.flagged)),
        ...group("Keeps being contradicted", "Results went against these more than once.", rows(r.contradicted)),
        ...group("Misled twice", "Runs that followed these went wrong at least twice.", rows(r.misled)),
        ...group("Imported files that changed", "Import them again to pick up the changes.",
          r.changed_imports.map((c) => h("div.note", h("div.mono", c.path), h("div.mute", c.reason)))),
      ];
      clear(list, parts.length ? parts : h("div.empty", h("div.big", "All clear"), "Nothing needs a look right now."));
    } catch (e) {
      clear(list, h("div.notice.err", errorText(e)));
    }
  }

  async function renderRun() {
    if (!runId) { clear(detail); return; }
    let mem: RunMemory;
    try { mem = await api.memoryRun(runId); } catch (e) { clear(detail, h("div.notice.err", errorText(e))); return; }
    clear(detail, runMemoryCard(mem, runWritten));
  }

  function addForm(): HTMLElement {
    const text = h("textarea", { rows: "3", placeholder: "Builds on this machine need the VS 2022 developer prompt." }) as HTMLTextAreaElement;
    const kindSel = h("select", h("option", { value: "fact" }, "Fact"), h("option", { value: "lesson" }, "Lesson"), h("option", { value: "preference" }, "Preference")) as HTMLSelectElement;
    const current = projects.find((p) => p.id === projectId);
    const project = h("input", { type: "text", value: tab === "project" && current ? current.name : "", placeholder: "Project (empty means every project)" }) as HTMLInputElement;
    return h("div.card",
      h("div.card-head", h("h3", "Add a note"), h("span.label", "starts at 80%")),
      h("div.card-pad", h("div.stack", { style: "gap:calc(12px * var(--space))" }, text,
        h("div", { style: "display:grid;grid-template-columns:140px 1fr;gap:calc(10px * var(--space))" }, kindSel, project),
        h("div", h("button.btn.btn-dark", { onclick: async () => {
          try {
            toast(await api.addMemory(text.value, kindSel.value, project.value) || "Saved");
            text.value = "";
            load();
          } catch (e) { toast(errorText(e), true); }
        } }, "Save note")))));
  }

  async function show() {
    renderTabs();
    renderBar();
    if (tab === "review") { clear(detail); await renderReview(); return; }
    if (tab === "run") {
      runWritten = runId ? (await api.run(runId, Number.MAX_SAFE_INTEGER).catch(() => null))?.memory || [] : [];
      renderList();
      await renderRun();
      return;
    }
    renderList();
    const m = all.find((x) => x.id === selected);
    if (m) renderDetail(m);
    else clear(detail, addForm());
  }

  async function load() {
    try {
      [all, projects, runs] = await Promise.all([api.memory(inactive), api.memoryProjects(), api.runs().catch(() => [] as RunSummary[])]);
      if (!projects.some((p) => p.id === projectId)) projectId = projects[0]?.id || "";
      if (!runs.some((r) => r.id === runId)) runId = runs[0]?.id || "";
      api.memoryReview().then((r) => {
        reviewCount = r.flagged.length + r.proposals.length + r.contradicted.length + r.misled.length + r.changed_imports.length;
        renderTabs();
      }).catch(() => {});
      await show();
    } catch (e) {
      clear(list, h("div.notice.err", errorText(e)));
    }
  }

  clear(page,
    h("header.head",
      h("div", h("div.label", "Living memory"), h("h1", "What it ", h("em", "remembers")),
        h("p.lede", "Lessons, facts, and preferences that runs wrote down or you added. Notes gain confidence when they hold up and lose it when they mislead.")),
      h("div.head-actions",
        h("button.btn.btn-line", { onclick: () => { selected = null; if (tab === "review" || tab === "run") { tab = "project"; show(); } else { renderList(); clear(detail, addForm()); } } }, "Add a note"),
        h("button.btn.btn-quiet", { title: "Delete every memory record, so runs start with no memory", onclick: async () => {
          if (!window.confirm("Clean memory?\n\nThis deletes every record: lessons, facts, preferences, project cards, and notes you added, for all projects. It cannot be undone.")) return;
          try { toast(await api.memoryWipe()); selected = null; clear(detail); await load(); } catch (e) { toast(errorText(e), true); }
        } }, "Clean memory"))),
    tabs, bar,
    h("div.mem-layout", list, detail));
  load();
  return page;
}

const PHASE_NAMES: Record<string, string> = { start: "At the start", step: "Before steps", stuck: "When stuck", compaction: "After a summary", pull: "Asked for by the model" };

/** The run view's Memory card: tokens by phase, records shown with their outcome, and candidates with their fate. */
export function runMemoryCard(mem: RunMemory | null, written: Memory[]): HTMLElement {
  const phases = mem ? mem.phases.filter((p) => p.injections) : [];
  return h("div.card",
    h("div.card-head", h("h3", "Memory"), h("span.label", mem ? `${mem.total_tokens.toLocaleString()} tokens` : "")),
    phases.length ? h("dl.kv.tok", { style: "padding:calc(12px * var(--space)) 18px" }, phases.map((p) => [h("dt", PHASE_NAMES[p.phase] || p.phase), h("dd", `${p.tokens.toLocaleString()} tokens in ${p.injections}`)])) : null,
    mem && mem.shown.length ? [h("div.card-head", h("h3", { style: "font-size:calc(16px * var(--text))" }, "Shown to the model")),
      mem.shown.map((s) => h("div.note", h("div.k", h("span.label", `m${s.id} · step ${s.step}`), h("span.mute", { style: "font-size:calc(12.5px * var(--text))" }, s.outcome)), h("div", short(s.note, 160))))] : null,
    mem && mem.candidates.length ? [h("div.card-head", h("h3", { style: "font-size:calc(16px * var(--text))" }, "Noticed during the run")),
      mem.candidates.map((c) => h("div.note", h("div.k", h("span.label", `${c.signal.replace(/_/g, " ")} · step ${c.step}`), h("span.mute", { style: "font-size:calc(12.5px * var(--text))" }, c.record ? `${c.fate}, m${c.record}` : c.fate)),
        c.note ? h("div", short(c.note, 160)) : null))] : null,
    h("div.card-head", h("h3", { style: "font-size:calc(16px * var(--text))" }, "Written down"), h("span.label", String(written.length))),
    written.length
      ? written.map((m) => h("div.note",
          h("div.k", h("span.label", `${m.kind} m${m.id}`), h("span.mute", { style: "font-size:calc(12.5px * var(--text))" }, `${Math.round(m.confidence * 100)}%`)),
          h("div", m.note || m.context)))
      : h("div.empty", "No memory notes from this run yet."));
}
