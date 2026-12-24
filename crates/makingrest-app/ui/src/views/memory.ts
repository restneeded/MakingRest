import {
  api,
  GameBrief,
  GameDetail,
  GameSummary,
  Memory,
  MemoryOp,
  MemoryOverview,
  MemoryProject,
  MemoryReview,
  PlaybookFilters,
  ProjectCard,
  RunMemory,
  RunSummary,
  TargetCrash,
  TargetFact,
} from "../api";
import { h, clear, status, when, ago, toast, errorText, short } from "../dom";
import { runLabel } from "../run-state.ts";
import type { App } from "../main";

type Tab = "games" | "playbook" | "runs" | "review";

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

const PHASE_NAMES: Record<string, string> = {
  start: "At the start", step: "Before steps", stuck: "When stuck",
  compaction: "After a summary", pull: "Asked for by the model", game: "Game memory",
  profile: "Tool profile",
};

const KIND_OPTIONS = [
  ["", "Every kind"], ["lesson", "Lesson"], ["fact", "Fact"], ["failure", "Failure"],
  ["win", "Win"], ["decision", "Decision"], ["mistake", "Mistake"], ["preference", "Preference"],
];

const TOPIC_OPTIONS = [
  ["", "Every topic"], ["command", "Command"], ["layout", "Layout"], ["convention", "Convention"],
  ["gotcha", "Gotcha"], ["decision", "Decision"], ["preference", "Preference"], ["process", "Process"],
  ["target", "Target"], ["engine", "Engine"], ["anti_cheat", "Anti-cheat"], ["recipe", "Recipe"],
  ["menu", "Menu"], ["tooling", "Tooling"],
];

const FACT_GROUPS: [string, string[]][] = [
  ["Offsets, fields & bindings", ["offset", "field", "binding"]],
  ["Signatures", ["signature"]],
  ["Structs, symbols & engine", ["struct", "symbol", "engine"]],
  ["Findings & notes", ["finding", "note"]],
];

function factGroup(kind: string): number {
  const i = FACT_GROUPS.findIndex(([, kinds]) => kinds.includes(kind.toLowerCase()));
  return i === -1 ? FACT_GROUPS.length - 1 : i;
}

function factStatusLine(f: TargetFact): string {
  const bits = [f.status];
  if (f.stale) bits.push("old version");
  if (f.conflict) bits.push("conflict");
  return bits.join(" · ");
}

function hashShort(hash: string | null | undefined, n = 12): string {
  if (!hash) return "none";
  return hash.length > n ? hash.slice(0, n) + "\u2026" : hash;
}

/** Kind, trigger and action, confidence, evidence, track record, last use, origin, and cost. */
function memRow(m: Memory, on: boolean, pick: () => void): HTMLElement {
  return h(`div.mem-item${on ? ".on" : ""}`, { onclick: pick },
    h("div.top",
      h("span", { style: "display:flex;gap:calc(8px * var(--space));align-items:center;flex-wrap:wrap" },
        h("span.chip", m.kind), m.pinned ? h("span.chip", "pinned") : null, h("span.label", `m${m.id}`),
        m.game_id ? h("span.chip", "game") : null),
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
      h("span", m.scope),
      h("span", `${m.tokens} tokens`)));
}

export function memoryView(app: App): HTMLElement {
  const page = h("div.page");
  const overviewBox = h("div.mem-overview");
  const tabs = h("div.tabs");
  const body = h("div");
  let tab: Tab = "games";
  let overview: MemoryOverview | null = null;
  let games: GameSummary[] = [];
  let gameQuery = "";
  let selectedGame: string | null = null;
  let detail: GameDetail | null = null;
  let detailBusy = false;
  let playbookFilters: PlaybookFilters = { query: "", game: "all", scope: "all", kind: "", topic: "", include_retired: false };
  let playbook: Memory[] = [];
  let playbookSelected: number | null = null;
  let projects: MemoryProject[] = [];
  let workspaceProjectId = "";
  let runs: RunSummary[] = [];
  let runId = "";
  let runMemory: RunMemory | null = null;
  let runGameFilter: string | null = null;
  let review: MemoryReview | null = null;

  function refreshOverview() {
    clear(overviewBox, overview
      ? [
          stat("Games", String(overview.games), "game profiles linked to targets"),
          stat("Current targets", String(overview.current_targets), "targets linked to a game"),
          stat("Target facts", `${overview.target_facts}`, `${overview.confirmed_facts} confirmed${overview.stale_facts ? ` · ${overview.stale_facts} old version` : ""}`),
          stat("Open crashes", String(overview.open_crashes), "open or diagnosed"),
          stat("Recipes", String(overview.recipes), "saved build, launch, verify, menu"),
          stat("Live notes", String(overview.live_lessons), "active lessons and facts"),
        ]
      : h("div.hint", "Loading memory summary\u2026"));
  }
  function stat(label: string, value: string, note: string): HTMLElement {
    return h("div.mem-stat", h("div.label", label), h("strong", value), h("span.hint", note));
  }

  function renderTabs() {
    const names: [Tab, string, number | null][] = [
      ["games", "Games", games.length],
      ["playbook", "Playbook", null],
      ["runs", "Runs", runs.length],
      ["review", "Needs a look", overview?.review_count ?? (review ? reviewCount(review) : null)],
    ];
    clear(tabs, names.map(([t, label, n]) => h(`button${tab === t ? ".on" : ""}`, {
      onclick: () => { tab = t; if (t === "runs" && !runId && runs.length) runId = pickRunForFilter()?.id || runs[0].id; show(); },
    }, label, n !== null ? h("span.count", String(n)) : null)));
  }

  function reviewCount(r: MemoryReview): number {
    return r.flagged.length + r.proposals.length + r.contradicted.length + r.misled.length
      + r.changed_imports.length + r.stale_games.length + r.open_crashes.length
      + r.unlinked_targets.length + r.facts_to_confirm.length;
  }

  async function act(work: () => Promise<unknown>, done: string, after?: () => Promise<void> | void) {
    try {
      const said = await work();
      toast(typeof said === "string" && said ? said : done);
      await (after ? after() : loadOverview());
    } catch (e) { toast(errorText(e), true); }
  }

  async function loadOverview() {
    try {
      overview = await api.memoryOverview();
      refreshOverview();
      renderTabs();
    } catch (e) { clear(overviewBox, h("div.notice.err", errorText(e))); }
  }

  async function loadGames() {
    try {
      games = await api.memoryGames();
      if (selectedGame && !games.some((g) => g.id === selectedGame)) selectedGame = null;
      if (!selectedGame && games.length) selectedGame = games[0].id;
      renderTabs();
    } catch (e) {
      games = [];
      toast(errorText(e), true);
    }
  }

  async function ensureSelectedGameDetail() {
    if (!selectedGame) {
      detail = null;
      return;
    }
    if (detail?.profile.id === selectedGame) return;
    detailBusy = true;
    try {
      detail = await api.memoryGame(selectedGame);
    } catch (e) {
      detail = null;
      toast(errorText(e), true);
    }
    detailBusy = false;
  }

  // ----- games tab -----

  function renderGames() {
    const list = h("div.card.game-list");
    const detailBox = h("div.stack.game-detail");
    const layout = h("div.mem-games-layout", list, detailBox);

    const search = h("input", {
      type: "text", value: gameQuery, placeholder: "Search games, exe, hash, engine, anti-cheat",
      oninput: (e: Event) => { gameQuery = (e.target as HTMLInputElement).value; renderList(); },
    });
    const listBody = h("div");
    function renderList() {
      const q = gameQuery.trim().toLowerCase();
      const shown = games.filter((g) => !q || [g.name, g.exe_name, g.engine || "", g.anti_cheat || "", g.current_hash || "", g.id]
        .some((s) => s.toLowerCase().includes(q)));
      if (!games.length) {
        clear(listBody, h("div.empty",
          h("div.big", "No game targets yet"),
          "Start a cheat run or probe a target binary; memory builds a game profile automatically.",
          h("div", { style: "margin-top:calc(12px * var(--space))" },
            h("button.btn.btn-dark", { onclick: () => app.go({ view: "new" }) }, "Start a run"))));
        return;
      }
      if (!shown.length) {
        clear(listBody, h("div.empty", h("div.big", "No matches"), "No game matches that search."));
        return;
      }
      clear(listBody, shown.map((g) => h(`div.game-row${g.id === selectedGame ? ".on" : ""}`, {
        onclick: () => selectGame(g.id),
      },
        h("div.game-row-top", h("strong", g.name), g.stale ? h("span.chip", "old version") : null),
        h("div.mute", { style: "font-size:calc(12px * var(--text))" }, g.exe_name || "no executable"),
        h("div.mute", { style: "font-family:var(--mono);font-size:calc(11px * var(--text))" }, `sha256:${hashShort(g.current_hash)}`),
        h("div.game-chips",
          g.engine ? h("span.chip", g.engine) : null,
          g.anti_cheat ? h("span.chip", g.anti_cheat) : null,
          h("span.chip", `${g.facts} facts`),
          g.open_crashes ? h("span.chip", `${g.open_crashes} open crashes`) : null,
          g.stale_facts ? h("span.chip", `${g.stale_facts} old` ) : null))));
    }
    renderList();

    clear(list, h("div.card-head", h("h3", "Games"), h("span.label", `${games.length} profiles`)),
      h("div.card-pad", { style: "padding-bottom:calc(10px * var(--space))" }, search), listBody);

    function renderDetail() {
      if (!selectedGame) {
        clear(detailBox, h("div.card", h("div.card-pad", h("div.empty",
          h("div.big", "No game selected"),
          "Game profiles appear here as soon as a run probes a target binary or you assign an unlinked target from Needs a look."))));
        return;
      }
      if (!detail || detail.profile.id !== selectedGame) {
        clear(detailBox, h("div.card", h("div.empty", detailBusy ? "Loading game memory\u2026" : "Select a game.")));
        return;
      }
      const d = detail;
      const p = d.profile;
      // The module a new run starts on, which the brief names too.
      const current = d.targets.find((t) => t.target_hash === d.brief.target_hash) || d.targets[0] || null;
      const moduleOf = (hash: string) => d.targets.find((t) => t.target_hash === hash)?.module || "target";
      const editBox = h("div");
      const mergeBox = h("div");

      function openEdit() {
        const engineList = `engine-suggestions-${p.id}`;
        const acList = `anticheat-suggestions-${p.id}`;
        const name = h("input", { type: "text", value: p.name, placeholder: "Game name" }) as HTMLInputElement;
        const exe = h("input", { type: "text", value: p.exe_name, placeholder: "game.exe" }) as HTMLInputElement;
        const engine = h("input", { type: "text", value: p.engine || "", placeholder: "native, dotnet, unity_il2cpp, unreal...", list: engineList }) as HTMLInputElement;
        const ac = h("input", { type: "text", value: p.anti_cheat || "", placeholder: "none, user_mode, kernel, dma_aware...", list: acList }) as HTMLInputElement;
        const engineOptions = h("datalist", { id: engineList },
          ["native", "dotnet", "unity_mono", "unity_il2cpp", "unreal", "source"].map((v) => h("option", { value: v })));
        const acOptions = h("datalist", { id: acList },
          ["none", "user_mode", "kernel", "dma_aware", "unknown"].map((v) => h("option", { value: v })));
        const modeSel = h("select",
          h("option", { value: "" }, "No preferred mode"),
          h("option", { value: "external" }, "External"),
          h("option", { value: "internal" }, "Internal"),
          h("option", { value: "dma" }, "DMA")) as HTMLSelectElement;
        modeSel.value = p.preferred_mode || "";
        const notes = h("textarea", { rows: "2", placeholder: "Notes about this game" }, p.notes || "") as HTMLTextAreaElement;
        const toolsBox = h("div.profile-preview", h("div.hint", "Checking the tools for this game\u2026"));
        let toolSeq = 0;
        async function loadToolsPreview() {
          const mine = ++toolSeq;
          const mode = modeSel.value || "external";
          try {
            const preview = await api.toolProfile({
              mode, game_id: p.id, menu_template: false, visual_goal: false, allow_control: false,
            });
            if (mine !== toolSeq) return;
            const v = preview.view;
            clear(toolsBox,
              h("div.profile-head",
                h("div", h("div.label", "Tools for this game"),
                  h("div.hint", `${v.tool_count} analysis tools \u00b7 ${v.mode} mode \u00b7 ${v.engine || "unknown"} engine${v.anti_cheat && v.anti_cheat !== "unknown" ? ` \u00b7 ${v.anti_cheat} anti-cheat` : ""}`))),
              h("div.profile-groups", v.groups.map((g) => h("div.profile-group",
                h("div.profile-group-title", g.title),
                h("div.profile-chips", g.items.map((item) => h("span.profile-chip", { title: item.detail }, item.label)))))),
              v.hints.length ? h("div.profile-hints", h("div.profile-hint", v.hints[0])) : null);
          } catch (e) {
            if (mine !== toolSeq) return;
            clear(toolsBox, h("div.label", "Tools for this game"), h("div.hint", `Could not preview tools: ${errorText(e)}`));
          }
        }
        modeSel.addEventListener("change", () => { void loadToolsPreview(); });
        clear(editBox, h("div.stack", { style: "gap:calc(10px * var(--space))" },
          engineOptions, acOptions,
          h("div.form-grid",
            h("label", h("span.label", "Name"), name),
            h("label", h("span.label", "Executable"), exe),
            h("label", h("span.label", "Engine"), engine),
            h("label", h("span.label", "Anti-cheat"), ac),
            h("label", h("span.label", "Preferred mode"), modeSel),
            h("label", { style: "grid-column:1 / -1" }, h("span.label", "Notes"), notes)),
          toolsBox,
          h("div", { style: "display:flex;gap:calc(8px * var(--space))" },
            h("button.btn.btn-dark", { onclick: () => act(() => api.memoryGameUpdate(p.id, {
              name: name.value, exe_name: exe.value, engine: engine.value, anti_cheat: ac.value,
              preferred_mode: modeSel.value, notes: notes.value,
            }), "Saved the game profile", reloadGame).then(openEditAfterSave) }, "Save"),
            h("button.btn.btn-quiet", { onclick: () => clear(editBox) }, "Cancel"))));
        void loadToolsPreview();
        function openEditAfterSave() { clear(editBox); }
      }
      function openMerge() {
        const others = games.filter((g) => g.id !== p.id);
        const pick = h("select", others.length
          ? others.map((g) => h("option", { value: g.id }, `${g.name} (${g.exe_name || "no exe"})`))
          : h("option", { value: "" }, "No other game to merge")) as HTMLSelectElement;
        clear(mergeBox, h("div.stack", { style: "gap:calc(8px * var(--space))" },
          h("div.hint", "Moves the other game's target versions, recipe slots, and notes into this profile."),
          h("div", { style: "display:flex;gap:calc(8px * var(--space));align-items:center;flex-wrap:wrap" }, pick,
            h("button.btn.btn-dark", { disabled: !others.length, onclick: () => {
              if (!pick.value) return;
              if (!window.confirm(`Merge ${others.find((g) => g.id === pick.value)?.name || pick.value} into ${p.name}?`)) return;
              act(() => api.memoryGameMerge(p.id, pick.value), "Merged game profiles", reloadGame).then(() => clear(mergeBox));
            } }, "Merge into this game"),
            h("button.btn.btn-quiet", { onclick: () => clear(mergeBox) }, "Cancel"))));
      }

      const factsHost = h("div");
      const factQuery = { value: "" };
      const factSource = { value: "all" };
      const factVersion = { value: "current" };
      function renderFacts() {
        const q = factQuery.value.trim().toLowerCase();
        const shown = d.facts.filter((f) => {
          if (factSource.value !== "all" && f.source !== factSource.value) return false;
          if (factVersion.value === "current" && (f.stale || !f.is_current)) return false;
          if (factVersion.value === "stale" && !(f.stale || !f.is_current)) return false;
          if (!q) return true;
          return `${f.kind} ${f.key} ${f.value} ${f.status} ${f.source}`.toLowerCase().includes(q);
        });
        const toolbar = h("div.fact-toolbar",
          h("input", { type: "text", value: factQuery.value, placeholder: "Search facts, offsets, signatures", oninput: (e: Event) => { factQuery.value = (e.target as HTMLInputElement).value; renderFacts(); } }),
          h("select", { onchange: (e: Event) => { factSource.value = (e.target as HTMLSelectElement).value; renderFacts(); } },
            h("option", { value: "all" }, "Both sources"),
            h("option", { value: "db" }, "binary.db"),
            h("option", { value: "re" }, "RE findings")),
          h("select", { onchange: (e: Event) => { factVersion.value = (e.target as HTMLSelectElement).value; renderFacts(); } },
            h("option", { value: "current" }, "Current version"),
            h("option", { value: "stale" }, "Old version"),
            h("option", { value: "all" }, "All versions")));
        (toolbar.children[1] as HTMLSelectElement).value = factSource.value;
        (toolbar.children[2] as HTMLSelectElement).value = factVersion.value;
        if (!d.facts.length) {
          clear(factsHost, toolbar, h("div.empty", "No facts yet. Probe the target binary or save findings with re_evidence."));
          return;
        }
        if (!shown.length) {
          clear(factsHost, toolbar, h("div.empty", "No facts match these filters."));
          return;
        }
        const groups: TargetFact[][] = FACT_GROUPS.map(() => []);
        for (const f of shown) groups[factGroup(f.kind)].push(f);
        clear(factsHost, toolbar,
          h("div.fact-list", groups.map((group, i) => group.length ? h("div.fact-group",
            h("div.fact-group-title", `${FACT_GROUPS[i][0]} `, h("span.count", String(group.length))),
            group.map(factRow)) : null)));
      }
      function factRow(f: TargetFact): HTMLElement {
        return h(`div.fact-row${f.outranked ? ".outranked" : ""}${f.stale ? ".stale" : ""}`,
          h("div.fact-main",
            h("div.fact-head",
              h("span.chip", f.source),
              h("span.chip", f.kind),
              h("span.fact-key.mono", f.key),
              h("span.fact-status", factStatusLine(f)),
              f.run_id ? h("span.mute", { style: "font-size:calc(11.5px * var(--text))" }, `run ${f.run_id}`) : null),
            h("div.fact-val.mono", f.value),
            h("div.fact-meta",
              f.evidence ? h("span", `evidence ${f.evidence}`) : null,
              f.tool ? h("span", `${f.tool}`) : null,
              f.confidence ? h("span", `${f.confidence} confidence`) : null,
              f.stale_reason ? h("span", f.stale_reason) : null,
              f.target_hash ? h("span.mono", { title: f.target_hash }, `${moduleOf(f.target_hash)} ${f.target_hash.slice(0, 8)}`) : null)),
          h("div.fact-actions",
            h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryFactUpdate(f.source, f.id, "confirm"), "Confirmed fact", reloadGame) }, "Confirm"),
            h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryFactUpdate(f.source, f.id, "stale"), "Marked stale", reloadGame) }, "Stale"),
            h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryFactUpdate(f.source, f.id, "refute"), "Refuted fact", reloadGame) }, "Refute")));
      }
      renderFacts();

      const recipeSlot = (title: string, slotData: typeof d.recipe.build) => h("div.recipe-slot",
        h("div.label", title),
        slotData ? h("div", h("div.mono", { style: "font-size:calc(12.5px * var(--text));overflow-wrap:anywhere" }, short(slotData.action, 180)),
          h("div.mute", { style: "font-size:calc(11.5px * var(--text))" }, `m${slotData.record_id} · ${Math.round(slotData.confidence * 100)}% confident`))
          : h("div.hint", "not saved yet"));

      const recordsBox = d.records.length
        ? d.records.map((r) => h("div.note.mem-mini", { onclick: () => openRecordInPlaybook(r.id) },
          h("div.k", h("span.label", `${r.kind} m${r.id}`),
            r.slot ? h("span.chip", r.slot) : null,
            h("span.mute", { style: "font-size:calc(12px * var(--text))" }, `${Math.round(r.confidence * 100)}%`)),
          h("div", short(r.note, 180))))
        : [h("div.empty", "No game-scoped lessons or recipe notes yet.")];

      const crashesBox = d.crashes.length
        ? d.crashes.map((c) => h("div.note",
            h("div.k", h("span.label.mono", c.signature), status(c.fix_status), h("span.mute", `x${c.count}`)),
            h("div", `${c.exception_name} at ${short(c.module, 60)}+0x${c.rva.toString(16)}${c.root_cause ? `: ${c.root_cause}` : ""}`),
            h("div.mute", { style: "font-size:calc(11.5px * var(--text))" }, `last seen ${when(c.last_seen)}${c.run_id ? ` · run ${c.run_id}` : ""}`)))
        : [h("div.empty", "No crashes recorded for this game.")];

      const gameRuns = runsForGame(d);
      const runsBox = gameRuns.length
        ? gameRuns.map((r) => h("div.note.mem-run-row", { onclick: () => openRunInTab(r.id) },
            h("div.k", h("span.label", short(r.goal || "Untitled run", 80)), status(r.status, runLabel(r))),
            h("div.mute", { style: "font-size:calc(12px * var(--text))" },
              `${when(r.started_ms)} · ${r.workbench_mode || "no mode"}${r.target_hash ? ` · target ${hashShort(r.target_hash, 10)}` : ""}`)))
        : [h("div.empty", "No runs are linked to this game yet.")];

      clear(detailBox,
        h("div.card",
          h("div.card-head game-head",
            h("div", h("div.label", "Game profile"),
              h("h2", p.name),
              h("div.mute", { style: "font-size:calc(12.5px * var(--text))" }, `${p.exe_name || "no executable"} · id ${p.id}`)),
            h("div.head-actions",
              h("button.btn.btn-line", { onclick: openEdit }, "Edit profile"),
              h("button.btn.btn-line", { onclick: openMerge }, "Merge"))),
          h("div.card-pad", h("div.stack", { style: "gap:calc(14px * var(--space))" },
            editBox, mergeBox,
            h("dl.kv",
              h("dt", "Current target"), h("dd.mono", current ? `sha256:${hashShort(current.target_hash, 20)}${current.version_label ? ` · ${current.version_label}` : ""}${current.is_current ? "" : " (old version)"}` : "none yet"),
              h("dt", "Versions"), h("dd", `${d.targets.length} target${d.targets.length === 1 ? "" : "s"}${d.stale_targets ? ` · ${d.stale_targets} older` : ""}`),
              h("dt", "Engine"), h("dd", p.engine || "unknown"),
              h("dt", "Anti-cheat"), h("dd", p.anti_cheat || "unknown"),
              h("dt", "Preferred mode"), h("dd", p.preferred_mode || "none"),
              p.notes ? [h("dt", "Notes"), h("dd", p.notes)] : null),
            h("div.game-chips",
              h("span.chip", `${d.facts.length} facts`),
              h("span.chip", `${d.crashes.filter((c) => c.fix_status === "open" || c.fix_status === "diagnosed").length} open crashes`),
              d.stale_facts ? h("span.chip", `${d.stale_facts} old-version facts`) : null,
              h("span.chip", `${d.records.length} game notes`))))),
        section("Run preview",
          h("div.hint", "What a run on this game is given, from the current build of every module. Facts its goal names move to the top. Use Preview to see that."),
          h("div.brief-stats", h("span.chip", `${d.brief.tokens} / ${d.brief.limit} tokens`),
            h("span.chip", `${d.brief.facts_included} facts`), d.brief.facts_omitted ? h("span.chip", `${d.brief.facts_omitted} omitted`) : null,
            h("span.chip", `${d.brief.crashes_included} crashes`), h("span.chip", `${d.brief.records_included} notes`),
            d.brief.stale_included ? h("span.chip", `${d.brief.stale_included} old version`) : null),
          d.brief.text ? h("pre.card-text", d.brief.text) : h("div.empty", "The game brief is empty. Probe a target or record facts to fill it."),
          d.card && d.card.text ? h("details.mem-card-preview", h("summary", `Workspace card preview (${d.card.tokens} tokens)`), h("pre.card-text", d.card.text)) : null),
        section("Facts", factsHost),
        section("Recipe & lessons",
          h("div.recipe-grid",
            recipeSlot("Build", d.recipe.build), recipeSlot("Launch", d.recipe.launch),
            recipeSlot("Verify", d.recipe.verify), recipeSlot("Menu", d.recipe.menu)),
          h("div", { style: "display:flex;justify-content:space-between;align-items:center;margin-top:calc(12px * var(--space))" },
            h("h4", "Game-scoped notes"),
            h("button.link-btn", { onclick: () => openGameInPlaybook(p.id) }, "Open in Playbook")),
          h("div.mem-scroll", recordsBox)),
        section("Crashes", h("div.mem-scroll", crashesBox)),
        section("Runs",
          h("button.link-btn", { onclick: () => openRunsForGame(p.id) }, "Open all runs for this game"),
          h("div.mem-scroll", runsBox)));

      function section(title: string, ...children: any[]): HTMLElement {
        return h("div.card.mem-section", h("div.card-head", h("h3", title)), h("div.card-pad", h("div.stack", { style: "gap:calc(10px * var(--space))" }, children)));
      }
    }

    function renderGamesBody() {
      renderList();
      renderDetail();
    }

    renderGamesBody();
    clear(body, layout);
  }

  async function selectGame(id: string) {
    if (selectedGame === id && detail?.profile.id === id) return;
    selectedGame = id;
    detail = null;
    detailBusy = true;
    if (tab === "games") renderGames();
    try {
      detail = await api.memoryGame(id);
    } catch (e) { toast(errorText(e), true); }
    detailBusy = false;
    if (tab === "games") renderGames();
  }

  async function reloadGame() {
    await Promise.all([loadGames(), loadOverview()]);
    if (selectedGame) {
      try { detail = await api.memoryGame(selectedGame); } catch { detail = null; }
    }
    if (tab === "games") renderGames();
  }

  // ----- playbook tab -----

  function renderPlaybook() {
    const bar = h("div.filters.playbook-filters");
    const list = h("div.card");
    const detailEl = h("div.stack");
    const layout = h("div.mem-layout", list, detailEl);

    const search = h("input", { type: "text", value: playbookFilters.query || "", placeholder: "Search notes, triggers, ids", oninput: (e: Event) => {
      playbookFilters.query = (e.target as HTMLInputElement).value;
      debounce(loadPlaybook);
    } });
    const gameSel = h("select", { onchange: (e: Event) => { playbookFilters.game = (e.target as HTMLSelectElement).value; loadPlaybook(); } },
      h("option", { value: "all" }, "Every game"),
      games.map((g) => h("option", { value: g.id }, g.name))) as HTMLSelectElement;
    gameSel.value = playbookFilters.game || "all";
    const scopeSel = h("select", { onchange: (e: Event) => {
      playbookFilters.scope = (e.target as HTMLSelectElement).value; renderPlaybookBar(); loadPlaybook();
    } },
      h("option", { value: "all" }, "Every scope"),
      h("option", { value: "game" }, "This game"),
      h("option", { value: "global" }, "Global"),
      h("option", { value: "workspace" }, "Workspace")) as HTMLSelectElement;
    scopeSel.value = playbookFilters.scope || "all";
    const kindSel = h("select", { onchange: (e: Event) => { playbookFilters.kind = (e.target as HTMLSelectElement).value; loadPlaybook(); } },
      KIND_OPTIONS.map(([v, l]) => h("option", { value: v }, l))) as HTMLSelectElement;
    kindSel.value = playbookFilters.kind || "";
    const topicSel = h("select", { onchange: (e: Event) => { playbookFilters.topic = (e.target as HTMLSelectElement).value; loadPlaybook(); } },
      TOPIC_OPTIONS.map(([v, l]) => h("option", { value: v }, l))) as HTMLSelectElement;
    topicSel.value = playbookFilters.topic || "";
    const retired = h("label.switch", h("input", { type: "checkbox", checked: !!playbookFilters.include_retired, onchange: (e: Event) => {
      playbookFilters.include_retired = (e.target as HTMLInputElement).checked; loadPlaybook();
    } }), h("span", "Show retired"));
    const workspaceBar = h("div.playbook-workspace");
    function renderPlaybookBar() {
      scopeSel.value = playbookFilters.scope || "all";
      if (playbookFilters.scope === "workspace") {
        const picker = h("select", { onchange: (e: Event) => { workspaceProjectId = (e.target as HTMLSelectElement).value; } },
          projects.length ? projects.map((p) => h("option", { value: p.id }, `${p.name} (${p.records})`)) : h("option", { value: "" }, "No workspace projects yet")) as HTMLSelectElement;
        if (!projects.some((p) => p.id === workspaceProjectId)) workspaceProjectId = projects[0]?.id || "";
        picker.value = workspaceProjectId;
        clear(workspaceBar,
          h("span.label", "Workspace"),
          picker,
          h("button.btn.btn-line", { onclick: () => openCard(workspaceProjectId, detailEl) }, "Workspace card"));
      } else {
        clear(workspaceBar);
      }
    }
    clear(bar, search, gameSel, scopeSel, kindSel, topicSel, retired, workspaceBar);
    renderPlaybookBar();

    let playTimer = 0;
    function debounce(fn: () => void) { window.clearTimeout(playTimer); playTimer = window.setTimeout(fn, 180); }

    async function loadPlaybook() {
      try {
        playbook = await api.memoryPlaybook(playbookFilters);
      } catch (e) {
        playbook = [];
        clear(list, h("div.notice.err", errorText(e)));
        return;
      }
      if (playbookSelected !== null && !playbook.some((m) => m.id === playbookSelected)) playbookSelected = null;
      renderPlaybookList();
      const m = playbook.find((x) => x.id === playbookSelected);
      if (m) await renderDetail(m, detailEl);
      else if (!detailEl.childElementCount) clear(detailEl, addNoteForm());
    }
    function renderPlaybookList() {
      if (!playbook.length) {
        const filtered = !!(playbookFilters.query || (playbookFilters.game && playbookFilters.game !== "all")
          || (playbookFilters.scope && playbookFilters.scope !== "all") || playbookFilters.kind || playbookFilters.topic);
        clear(list, h("div.empty", h("div.big", filtered ? "No notes match" : "No notes yet"),
          filtered ? "Try clearing a filter or showing retired notes." : "Runs write lessons, facts, and game notes here as they go. You can add your own with Add a note."));
        return;
      }
      clear(list, playbook.map((m) => memRow(m, m.id === playbookSelected, () => {
        playbookSelected = m.id;
        renderPlaybookList();
        renderDetail(m, detailEl);
      })));
    }
    renderPlaybookList();
    clear(body, h("div.stack", { style: "gap:calc(14px * var(--space))" }, bar, layout));
    const selected = playbook.find((m) => m.id === playbookSelected);
    if (selected) renderDetail(selected, detailEl);
    else if (!playbook.length) loadPlaybook();
  }

  function openRecordInPlaybook(id: number) {
    tab = "playbook";
    playbookFilters = { query: `m${id}`, game: "all", scope: "all", kind: "", topic: "", include_retired: true };
    playbookSelected = id;
    show();
  }

  function openGameInPlaybook(gameId: string) {
    tab = "playbook";
    playbookFilters = { query: "", game: gameId, scope: "all", kind: "", topic: "", include_retired: false };
    playbookSelected = null;
    show();
  }

  function openRunInTab(id: string) {
    tab = "runs";
    runId = id;
    show();
  }

  function openRunsForGame(gameId: string) {
    tab = "runs";
    runGameFilter = gameId;
    runId = "";
    const picked = pickRunForFilter();
    if (picked) runId = picked.id;
    show();
  }

  // ----- record detail and card editor (shared Playbook / review actions) -----

  function scopeOptions(): HTMLElement[] {
    return [
      h("option", { value: "global" }, "Global, every project"),
      ...projects.map((p) => h("option", { value: p.id }, `Workspace ${p.name}`)),
      ...games.map((g) => h("option", { value: `game:${g.id}` }, `Game ${g.name}`)),
    ];
  }

  function opButton(m: Memory, which: MemoryOp, label: string, confirmText?: string): HTMLElement {
    return h("button.btn.btn-quiet", { onclick: () => {
      if (confirmText && !window.confirm(confirmText)) return;
      if (which === "purge") playbookSelected = null;
      act(() => api.memoryUpdate(m.id, which), "Done", async () => {
        await Promise.all([loadOverview(), loadGames()]);
        await reloadAfterRecordChange(m.id);
      });
    } }, label);
  }

  async function reloadAfterRecordChange(_changedId?: number) {
    if (tab === "playbook") await loadPlaybookAfterAction();
    else if (tab === "review") await loadReview();
    else if (tab === "games" && selectedGame) await reloadGame();
  }

  async function loadPlaybookAfterAction() {
    try { playbook = await api.memoryPlaybook(playbookFilters); } catch { playbook = []; }
    if (playbookSelected !== null && !playbook.some((m) => m.id === playbookSelected)) playbookSelected = null;
    if (tab === "playbook") renderPlaybook();
    else if (tab === "review") show();
  }

  function editForm(m: Memory, box: HTMLElement) {
    const trigger = h("input", { type: "text", value: m.context, placeholder: "When this applies" }) as HTMLInputElement;
    const action = h("textarea", { rows: "3" }, m.note) as HTMLTextAreaElement;
    clear(box, h("div.stack", { style: "gap:calc(10px * var(--space))" },
      h("div.hint", "Your edit is checked for secrets again and saved as your note at 80% confidence."),
      trigger, action,
      h("div", { style: "display:flex;gap:calc(8px * var(--space))" },
        h("button.btn.btn-dark", { onclick: () => act(() => api.memoryEdit(m.id, trigger.value, action.value), "Saved your edit", async () => {
          await loadOverview();
          await reloadAfterRecordChange(m.id);
        }) }, "Save"),
        h("button.btn.btn-quiet", { onclick: () => clear(box) }, "Cancel"))));
  }

  function moveForm(m: Memory, box: HTMLElement) {
    const to = h("select", scopeOptions()) as HTMLSelectElement;
    to.value = m.game_id ? `game:${m.game_id}` : (m.project_id || "global");
    if (![...to.options].some((o) => o.value === to.value)) to.value = "global";
    clear(box, h("div", { style: "display:flex;gap:calc(8px * var(--space));align-items:center;flex-wrap:wrap" }, to,
      h("button.btn.btn-dark", { onclick: () => act(() => api.memoryScope(m.id, to.value), "Moved", async () => {
        await Promise.all([loadOverview(), loadGames()]);
        await reloadAfterRecordChange(m.id);
      }) }, "Move"),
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
          act(() => api.memoryMerge(m.id, n), "Merged", () => reloadAfterRecordChange(m.id));
        } }, "Merge"),
        h("button.btn.btn-quiet", { onclick: () => clear(box) }, "Cancel"))));
  }

  async function renderDetail(m: Memory, container: HTMLElement) {
    const hist = h("div", h("div.empty", "Loading history\u2026"));
    const formBox = h("div");
    const live = m.status === "active" || m.status === "flagged";
    const game = m.game_id ? games.find((g) => g.id === m.game_id) : null;
    clear(container, h("div.card",
      h("div.card-head", h("h3", `${m.kind[0].toUpperCase()}${m.kind.slice(1)} m${m.id}`), status(m.status)),
      h("div.card-pad", h("div.stack", { style: "gap:calc(14px * var(--space))" },
        m.context ? h("div.mute", `When ${m.context}`) : null,
        h("div", { style: "font-family:var(--ser);font-size:calc(20px * var(--text));line-height:1.35" }, m.note || "(no note)"),
        h("div.mem-actions",
          opButton(m, m.pinned ? "unpin" : "pin", m.pinned ? "Unpin" : "Pin"),
          h("button.btn.btn-quiet", { onclick: () => editForm(m, formBox) }, "Edit"),
          h("button.btn.btn-quiet", { onclick: () => moveForm(m, formBox) }, "Change scope"),
          h("button.btn.btn-quiet", { onclick: () => mergeForm(m, formBox) }, "Merge"),
          live ? opButton(m, "retire", "Retire") : opButton(m, "restore", "Restore"),
          opButton(m, "delete", "Delete", `Delete m${m.id}? It is retired and will not be captured again from a later run.`),
          opButton(m, "purge", "Purge", `Purge m${m.id} for good? Its text, evidence, and history are removed and cannot be brought back. Only a tombstone is kept so it is not captured again.`)),
        formBox,
        game ? h("div.hint", "Game: ", h("button.link-btn", { onclick: () => selectGameAndShow(game.id) }, game.name)) : null,
        h("dl.kv",
          m.why ? [h("dt", "Why"), h("dd", m.why)] : null,
          m.error ? [h("dt", "Error"), h("dd.mono", m.error)] : null,
          m.attempted_fix ? [h("dt", "Tried"), h("dd", m.attempted_fix)] : null,
          h("dt", "Confidence"), h("dd", `${Math.round(m.confidence * 100)}% · ${m.confirmations} confirmed, ${m.contradictions} contradicted`),
          h("dt", "Track record"), h("dd", `shown ${m.shown}, helped ${m.helped}, misled ${m.misled}`),
          h("dt", "Scope"), h("dd", m.scope),
          m.topic ? [h("dt", "Topic"), h("dd", m.topic)] : null,
          m.slot ? [h("dt", "Slot"), h("dd.mono", m.slot)] : null,
          m.target_hash ? [h("dt", "Target"), h("dd.mono", m.target_hash)] : null,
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

  async function selectGameAndShow(id: string) {
    tab = "games";
    selectedGame = id;
    detail = null;
    detailBusy = true;
    show();
    try { detail = await api.memoryGame(id); } catch (e) { toast(errorText(e), true); }
    detailBusy = false;
    if (tab === "games") renderGames();
  }

  async function openCard(projectId: string, container: HTMLElement) {
    clear(container, h("div.card", h("div.empty", "Loading the card\u2026")));
    let card: ProjectCard;
    try { card = await api.memoryCard(projectId); } catch (e) { clear(container, h("div.notice.err", errorText(e))); return; }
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
    clear(container, h("div.card",
      h("div.card-head", h("h3", "Workspace card"), h("span.label", `${card.tokens} of ${card.limit} tokens`)),
      h("div.card-pad", h("div.stack", { style: "gap:calc(14px * var(--space))" },
        h("div.hint", "This exact text goes into the system message of every run in this workspace."),
        card.text ? h("pre.card-text", card.text) : h("div.empty", "The card is empty. A scan or a few runs will fill it."),
        card.rows.length ? h("div", card.rows.map((r) => h("div.card-sec",
          h("span", short(r.note, 90)), h("span.mute", `${r.tokens} tokens`),
          h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryUpdate(r.id, r.pinned ? "unpin" : "pin"), "Done", () => openCard(projectId, container)) }, r.pinned ? "Unpin" : "Pin")))) : null,
        h("div.section-title", h("h2", { style: "font-size:calc(18px * var(--text))" }, "Sections and quotas")),
        sections, total,
        h("div", { style: "display:flex;gap:calc(8px * var(--space))" },
          h("button.btn.btn-dark", { onclick: async () => {
            try { card = await api.memorySaveLayout(projectId, layout); toast("Saved the card layout"); openCard(projectId, container); } catch (e) { toast(errorText(e), true); }
          } }, "Save layout"),
          h("button.btn.btn-line", { onclick: async () => {
            try { toast(await api.memoryRescan(projectId)); await Promise.all([loadOverview(), loadGames()]); openCard(projectId, container); } catch (e) { toast(errorText(e), true); }
          } }, "Rescan the workspace"))))));
  }

  function addNoteForm(): HTMLElement {
    const text = h("textarea", { rows: "3", placeholder: "Builds on this machine need the VS 2022 developer prompt." }) as HTMLTextAreaElement;
    const kindSel = h("select", h("option", { value: "fact" }, "Fact"), h("option", { value: "lesson" }, "Lesson"), h("option", { value: "preference" }, "Preference")) as HTMLSelectElement;
    const project = h("input", { type: "text", value: "", placeholder: "Workspace project name (empty means global)" }) as HTMLInputElement;
    return h("div.card",
      h("div.card-head", h("h3", "Add a note"), h("span.label", "starts at 80%")),
      h("div.card-pad", h("div.stack", { style: "gap:calc(12px * var(--space))" }, text,
        h("div", { style: "display:grid;grid-template-columns:140px 1fr;gap:calc(10px * var(--space))" }, kindSel, project),
        h("div", h("button.btn.btn-dark", { onclick: async () => {
          try {
            toast(await api.addMemory(text.value, kindSel.value, project.value) || "Saved");
            text.value = "";
            await Promise.all([loadOverview()]);
            if (tab === "playbook") { await loadPlaybookAfterAction(); }
          } catch (e) { toast(errorText(e), true); }
        } }, "Save note")))));
  }

  // ----- runs tab -----

  function pickRunForFilter(): RunSummary | null {
    const list = runsForFilter();
    return list[0] || null;
  }
  function runsForGame(d: GameDetail): RunSummary[] {
    return runs.filter((r) => r.game_id === d.profile.id || r.game === d.profile.name
      || (!!r.target_hash && d.targets.some((t) => t.target_hash === r.target_hash)));
  }
  function runsForFilter(): RunSummary[] {
    if (!runGameFilter) return runs;
    const game = games.find((g) => g.id === runGameFilter);
    return runs.filter((r) => r.game_id === runGameFilter || (game && r.game === game.name));
  }

  function renderRuns() {
    const bar = h("div.filters");
    const list = h("div.card.run-list");
    const detailEl = h("div.stack");
    const layout = h("div.mem-layout", list, detailEl);
    const filtered = runsForFilter();
    const game = runGameFilter ? games.find((g) => g.id === runGameFilter) : null;
    const picker = h("select", { onchange: (e: Event) => { runId = (e.target as HTMLSelectElement).value; loadRun(); } },
      filtered.length ? filtered.map((r) => h("option", { value: r.id }, `${short(r.goal || "Untitled run", 70)} · ${when(r.started_ms)}`)) : h("option", { value: "" }, "No runs yet")) as HTMLSelectElement;
    if (!filtered.some((r) => r.id === runId)) runId = filtered[0]?.id || "";
    picker.value = runId;
    clear(bar, picker, game ? h("span.chip", `Linked to ${game.name}`) : null, game ? h("button.btn.btn-quiet", { onclick: () => { runGameFilter = null; runId = ""; renderRuns(); } }, "Show every run") : null);
    if (runGameFilter && !filtered.length) runGameFilter = null;

    function renderRunList() {
      if (!filtered.length) {
        clear(list, h("div.empty", h("div.big", "No runs yet"), "Memory activity appears here after a run starts."));
        return;
      }
      clear(list, filtered.map((r) => h(`div.mem-item${r.id === runId ? ".on" : ""}`, {
        onclick: () => { runId = r.id; picker.value = runId; renderRunList(); loadRun(); },
      },
        h("div.top", h("span.label", short(r.goal || "Untitled run", 90)), status(r.status, runLabel(r))),
        h("div.mem-meta",
          h("span", when(r.started_ms)),
          r.game ? h("span", r.game) : null,
          r.workbench_mode ? h("span", r.workbench_mode) : null,
          h("span", `${r.steps} steps`),
          r.tokens.memory ? h("span", `${r.tokens.memory.injections} memory injections`) : null))));
    }
    function emptyRunDetail() {
      clear(detailEl, h("div.card", h("div.empty", "Pick a run to see what memory it received and saved.")));
    }
    function renderRunDetail() {
      if (!runMemory) { emptyRunDetail(); return; }
      const mem = runMemory;
      const summary = runs.find((r) => r.id === runId);
      const gameName = mem.game || summary?.game || (mem.game_id ? games.find((g) => g.id === mem.game_id)?.name : null) || null;
      const phases = mem.phases.filter((p) => p.injections);
      const factsList = mem.target_facts.length || mem.target_crashes.length
        ? [
            ...mem.target_facts.map((f) => h("div.fact-row.mem-mini",
              h("div.fact-main",
                h("div.fact-head", h("span.chip", f.source), h("span.chip", f.kind), h("span.fact-key.mono", f.key), h("span.fact-status", factStatusLine(f))),
                h("div.fact-val.mono", f.value),
                f.run_id ? h("div.fact-meta", `run ${f.run_id}`) : null),
              h("div.fact-actions", f.game_id ? h("button.btn.btn-quiet", { onclick: () => selectGameAndShow(f.game_id!) }, "Open game") : null))),
            ...mem.target_crashes.map((c) => h("div.note.mem-mini",
              h("div.k", h("span.label.mono", c.signature), status(c.fix_status), h("span.mute", `x${c.count}`)),
              h("div", `${c.exception_name}${c.root_cause ? `: ${c.root_cause}` : ""}`),
              c.game_id ? h("button.link-btn", { onclick: () => selectGameAndShow(c.game_id!) }, "Open game") : null)),
          ]
        : [h("div.empty", "This run saved no target facts or crashes.")];

      clear(detailEl,
        h("div.card",
          h("div.card-head",
            h("div", h("div.label", "Run memory"),
              h("h3", { style: "font-size:calc(18px * var(--text));margin-top:4px" }, short(summary?.goal || runId, 120)),
              h("div.mute", { style: "font-size:calc(12px * var(--text))" }, `${runId}${gameName ? ` · ${gameName}` : ""}${mem.mode ? ` · ${mem.mode}` : ""}${mem.target_hash ? ` · sha256:${hashShort(mem.target_hash)}` : ""}`)),
            summary ? status(summary.status, runLabel(summary)) : null),
          h("div.card-pad", h("div.stack", { style: "gap:calc(12px * var(--space))" },
            phases.length
              ? h("dl.kv.tok", phases.map((p) => [h("dt", PHASE_NAMES[p.phase] || p.phase), h("dd", `${p.tokens.toLocaleString()} tokens in ${p.injections}`)]))
              : h("div.hint", "No memory text was injected in this run."),
            mem.game_brief ? h("div.brief-summary",
              h("div.label", "Game brief injected"),
              h("div.brief-stats", h("span.chip", `${mem.game_brief.tokens} tokens`),
                h("span.chip", `${mem.game_brief.facts} facts`),
                mem.game_brief.facts_omitted ? h("span.chip", `${mem.game_brief.facts_omitted} omitted`) : null,
                h("span.chip", `${mem.game_brief.crashes} crashes`),
                h("span.chip", `${mem.game_brief.notes} notes`),
                mem.game_brief.stale ? h("span.chip", `${mem.game_brief.stale} old version`) : null)) : null,
            mem.brief_preview ? h("details.mem-card-preview",
              h("summary", "Game brief as this run would get it now"),
              mem.brief_preview.text ? h("pre.card-text", mem.brief_preview.text) : h("div.hint", "Empty.")) : null))),
        h("div.card.mem-section",
          h("div.card-head", h("h3", "Target facts & crashes saved")),
          h("div.card-pad", h("div.mem-scroll", factsList))),
        h("div.card.mem-section",
          h("div.card-head", h("h3", "Shown to the model"), h("span.label", String(mem.shown.length))),
          h("div.card-pad", mem.shown.length
            ? h("div.mem-scroll", mem.shown.map((s) => h("div.note.mem-mini", { onclick: () => openRecordInPlaybook(s.id) },
                h("div.k", h("span.label", `m${s.id} · step ${s.step} · ${PHASE_NAMES[s.phase] || s.phase}`),
                  h("span.mute", { style: "font-size:calc(12px * var(--text))" }, s.outcome)),
                h("div", short(s.note, 180)))))
            : h("div.empty", "No memory records were shown."))),
        h("div.card.mem-section",
          h("div.card-head", h("h3", "Noticed during the run"), h("span.label", String(mem.candidates.length))),
          h("div.card-pad", mem.candidates.length
            ? h("div.mem-scroll", mem.candidates.map((c) => h("div.note.mem-mini",
                h("div.k", h("span.label", `${c.signal.replace(/_/g, " ")} · step ${c.step}`),
                  h("span.mute", { style: "font-size:calc(12px * var(--text))" }, c.record ? `${c.fate}, m${c.record}` : c.fate)),
                c.note ? h("div", short(c.note, 160)) : null)))
            : h("div.empty", "No candidates were staged."))),
        h("div.card.mem-section",
          h("div.card-head", h("h3", "Written to memory"), h("span.label", String(mem.written.length))),
          h("div.card-pad", mem.written.length
            ? h("div.mem-scroll", mem.written.map((m) => h("div.note.mem-mini", { onclick: () => openRecordInPlaybook(m.id) },
                h("div.k", h("span.label", `${m.kind} m${m.id}`), h("span.mute", { style: "font-size:calc(12px * var(--text))" }, `${Math.round(m.confidence * 100)}%`)),
                h("div", m.note || m.context))))
            : h("div.empty", "No memory records from this run."))));
    }
    async function loadRun() {
      if (!runId) { runMemory = null; renderRunDetail(); return; }
      clear(detailEl, h("div.card", h("div.empty", "Loading run memory\u2026")));
      try { runMemory = await api.memoryRun(runId); } catch (e) { runMemory = null; clear(detailEl, h("div.notice.err", errorText(e))); return; }
      renderRunDetail();
    }
    renderRunList();
    clear(body, h("div.stack", { style: "gap:calc(14px * var(--space))" }, bar, layout));
    loadRun();
  }

  // ----- needs a look tab -----

  async function loadReview() {
    try { review = await api.memoryReview(); } catch (e) { review = null; clear(body, h("div.notice.err", errorText(e))); return; }
    if (tab === "review") renderReview();
  }

  function renderReview() {
    const r = review;
    if (!r) { clear(body, h("div.empty", "Loading\u2026")); return; }
    const gamesById = new Map(games.map((g) => [g.id, g]));
    const group = (title: string, help: string, items: HTMLElement[], total = items.length) => items.length
      ? [h("div.review-group", h("div.card-head", h("h3", title), h("span.label", total > items.length ? `${items.length} of ${total}` : String(items.length))),
          h("div.hint", { style: "padding:calc(8px * var(--space)) 18px" }, help), h("div", items))] : [];

    const staleRows = r.stale_games.map((g) => h("div.note.review-row",
      h("div.k", h("span.label", g.name), h("span.mute", `${g.stale_facts} old-version facts · ${g.targets} versions`)),
      h("div", g.exe_name || "no executable"),
      h("div.mem-actions", h("button.btn.btn-quiet", { onclick: () => selectGameAndShow(g.id) }, "Open game"))));

    const crashRows = r.open_crashes.map((c: TargetCrash) => h("div.note.review-row",
      h("div.k", h("span.label.mono", c.signature), status(c.fix_status), h("span.mute", `x${c.count}`)),
      h("div", `${c.exception_name}${c.root_cause ? `: ${c.root_cause}` : ""}`),
      h("div.mem-actions", c.game_id ? h("button.btn.btn-quiet", { onclick: () => selectGameAndShow(c.game_id!) }, `Open ${gamesById.get(c.game_id)?.name || "game"}`) : null,
        c.run_id ? h("button.btn.btn-quiet", { onclick: () => openRunInTab(c.run_id!) }, "Open run") : null)));

    const unlinkedRows = r.unlinked_targets.map((u) => {
      const suggested = (u.path.split(/[\\/]/).pop() || "game").replace(/\.[^.]+$/, "");
      const pick = h("select", { style: "width:auto" },
        h("option", { value: "" }, "New game named\u2026"),
        games.map((g) => h("option", { value: g.id }, g.name))) as HTMLSelectElement;
      const name = h("input", { type: "text", value: suggested, placeholder: "Game name", style: "width:170px" }) as HTMLInputElement;
      return h("div.note.review-row",
        h("div.k", h("span.label.mono", hashShort(u.hash, 16)), h("span.chip", u.source), h("span.mute", `${u.facts} facts`)),
        h("div.mono", { style: "font-size:calc(12px * var(--text));overflow-wrap:anywhere" }, u.path || "(no path)"),
        h("div", { style: "display:flex;gap:calc(8px * var(--space));align-items:center;flex-wrap:wrap;margin-top:calc(6px * var(--space))" },
          pick, name,
          h("button.btn.btn-dark.btn-small", { onclick: () => {
            const target = pick.value || name.value.trim();
            if (!target) { toast("Pick a game or type a new game name", true); return; }
            act(() => api.memoryAssignTarget(u.hash, target), "Assigned target", async () => {
              await loadReview();
              await Promise.all([loadGames(), loadOverview()]);
            });
          } }, "Assign target")));
    });

    const factRows = r.facts_to_confirm.map((f) => h("div.fact-row",
      h("div.fact-main",
        h("div.fact-head", h("span.chip", f.source), h("span.chip", f.kind), h("span.fact-key.mono", f.key), h("span.fact-status", factStatusLine(f))),
        h("div.fact-val.mono", f.value),
        h("div.fact-meta", f.game_id ? h("span", gamesById.get(f.game_id)?.name || "game") : null,
          f.run_id ? h("span", `run ${f.run_id}`) : null,
          f.evidence ? h("span", `evidence ${f.evidence}`) : null)),
      h("div.fact-actions",
        h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryFactUpdate(f.source, f.id, "confirm"), "Confirmed fact", loadReviewThenGames) }, "Confirm"),
        h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryFactUpdate(f.source, f.id, "stale"), "Marked stale", loadReviewThenGames) }, "Stale"),
        h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryFactUpdate(f.source, f.id, "refute"), "Refuted fact", loadReviewThenGames) }, "Refute"),
        f.game_id ? h("button.btn.btn-quiet", { onclick: () => selectGameAndShow(f.game_id!) }, "Open game") : null)));
    async function loadReviewThenGames() { await Promise.all([loadGames(), loadOverview()]); await loadReview(); }

    const rows = (ms: Memory[]) => ms.map((m) => h("div.note.review-row", { onclick: () => openRecordInPlaybook(m.id) },
      h("div.k", h("span.label", `${m.kind} m${m.id}`), status(m.status), h("span.mute", m.scope)),
      h("div", short(m.note || m.context, 180)),
      h("div.mute", { style: "font-size:calc(12px * var(--text))" }, `${short(m.context || "", 90)} · helped ${m.helped}, misled ${m.misled}`)));

    const parts = [
      ...group("Stale after a game update", "Older target versions and their facts. Confirm or stale individual facts in the game profile.",
        staleRows),
      ...group("Open crashes", "Crash signatures with no fix yet. Open the game or the run for the dump and diagnosis.",
        crashRows),
      ...group("Unlinked targets", "Targets in memory.db or binary.db that no game owns yet. Assign one to a game profile.",
        unlinkedRows),
      ...group("Facts to confirm", ["Observed or inferred offsets, signatures, and symbols on current targets.", r.facts_to_confirm_cutoff].filter(Boolean).join(" "),
        factRows.map((row) => h("div.review-fact", row)), r.facts_to_confirm_total),
      ...group("Proposed for every project", "These held up in more than one place. Apply makes them global, with project names taken out.",
        r.proposals.map((p) => h("div.note.review-row",
          h("div", p.text),
          h("div.mute", { style: "font-size:calc(12.5px * var(--text))" }, `m${p.record.id} · ${p.record.scope}`),
          h("div.mem-actions",
            h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryProposal(p.record.id, true), "Made global", async () => { await loadOverview(); await loadReview(); }) }, "Apply"),
            h("button.btn.btn-quiet", { onclick: () => act(() => api.memoryProposal(p.record.id, false), "Dismissed", loadReview) }, "Dismiss"))))),
      ...group("Flagged", "Unsure notes. Runs see them marked with a question mark.", rows(r.flagged)),
      ...group("Keeps being contradicted", "Results went against these more than once.", rows(r.contradicted)),
      ...group("Misled twice", "Runs that followed these went wrong at least twice.", rows(r.misled)),
      ...group("Imported files that changed", "Import them again to pick up the changes.",
        r.changed_imports.map((c) => h("div.note.review-row", h("div.mono", c.path), h("div.mute", c.reason)))),
    ];
    clear(body, parts.length ? h("div.review-list", parts) : h("div.card", h("div.card-pad", h("div.empty",
      h("div.big", "All clear"), "Nothing needs a look right now."))));
  }

  // ----- what a run sees preview -----

  function openPreviewModal() {
    const overlay = h("div.mem-modal-overlay", { onclick: (e: Event) => { if (e.target === overlay) close(); } });
    const card = h("div.mem-modal-card");
    const content = h("div.stack", { style: "gap:calc(12px * var(--space))" });
    const close = () => { overlay.remove(); document.removeEventListener("keydown", onKey); };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") close(); };
    document.addEventListener("keydown", onKey);
    clear(card,
      h("div.card-head", h("div", h("div.label", "Run preview"), h("h3", "What a run sees")),
        h("button.btn.btn-quiet", { onclick: close }, "Close")),
      h("div.card-pad", content));
    overlay.append(card);
    document.body.append(overlay);
    (async () => {
      if (!games.length) {
        clear(content, h("div.empty", h("div.big", "No game profiles yet"),
          "Once a run probes a target binary, its game brief is rendered here and injected before the model acts."));
        return;
      }
      const select = h("select", { onchange: () => { mode.value = preferredMode(); void loadBrief(); void search(); } },
        games.map((g) => h("option", { value: g.id }, `${g.name} (${g.exe_name || "no exe"})`))) as HTMLSelectElement;
      select.value = selectedGame && games.some((g) => g.id === selectedGame) ? selectedGame : games[0].id;
      const preferredMode = () => games.find((g) => g.id === select.value)?.preferred_mode || "external";
      const mode = h("select", { onchange: () => loadBrief() },
        h("option", { value: "external" }, "External"),
        h("option", { value: "internal" }, "Internal"),
        h("option", { value: "dma" }, "DMA")) as HTMLSelectElement;
      mode.value = preferredMode();
      let goalTimer = 0;
      let searchTimer = 0;
      const goal = h("input", { type: "text", placeholder: "Goal of the run", oninput: () => {
        window.clearTimeout(goalTimer);
        goalTimer = window.setTimeout(loadBrief, 180);
      } }) as HTMLInputElement;
      const query = h("input", { type: "text", placeholder: "Try a memory search", oninput: () => {
        window.clearTimeout(searchTimer);
        searchTimer = window.setTimeout(search, 180);
      } }) as HTMLInputElement;
      const host = h("div");
      const found = h("div");
      let briefSeq = 0;
      let searchSeq = 0;
      clear(content, h("div.hint", "The game brief a new run is given before its first model call, at most 500 tokens. It covers the current build of every module, and facts the goal names come first."),
        h("div.fact-toolbar", h("span.label", "Game"), select, mode, goal),
        host,
        h("div.hint", "The target facts and crashes the run finds with memory_search."),
        h("div.fact-toolbar", query),
        found);
      void loadBrief();
      async function search() {
        const mine = ++searchSeq;
        if (!query.value.trim()) { clear(found); return; }
        try {
          const lines = await api.memoryGameSearch(select.value, query.value);
          if (mine !== searchSeq) return;
          clear(found, lines.length ? h("pre.card-text", lines.join("\n")) : h("div.empty", "No target facts or crashes match."));
        } catch (e) { if (mine === searchSeq) clear(found, h("div.notice.err", errorText(e))); }
      }
      async function loadBrief() {
        const mine = ++briefSeq;
        try {
          const brief: GameBrief = await api.memoryGameBrief(select.value, { goal: goal.value.trim(), mode: mode.value });
          if (mine !== briefSeq) return;
          clear(host, h("div.brief-stats",
              h("span.chip", `${brief.tokens} / ${brief.limit} tokens`),
              h("span.chip", `${brief.facts_included} facts`),
              brief.facts_omitted ? h("span.chip", `${brief.facts_omitted} omitted`) : null,
              h("span.chip", `${brief.crashes_included} crashes`),
              h("span.chip", `${brief.records_included} notes`),
              brief.stale_included ? h("span.chip", `${brief.stale_included} old version`) : null),
            brief.text ? h("pre.card-text", brief.text) : h("div.empty", "The brief is empty. Probe a target or record facts to fill it."));
        } catch (e) { if (mine === briefSeq) clear(host, h("div.notice.err", errorText(e))); }
      }
    })();
  }

  async function loadProjects() {
    try { projects = await api.memoryProjects(); } catch { projects = []; }
    if (!projects.some((p) => p.id === workspaceProjectId)) workspaceProjectId = projects[0]?.id || "";
  }

  async function loadRuns() {
    try { runs = await api.runs(); } catch { runs = []; }
    renderTabs();
  }

  async function show() {
    renderTabs();
    if (tab === "games") {
      await loadGames();
      await ensureSelectedGameDetail();
      renderGames();
    } else if (tab === "playbook") {
      await loadProjects();
      renderPlaybook();
    } else if (tab === "runs") {
      await loadRuns();
      renderRuns();
    } else {
      if (!games.length) await loadGames();
      await loadReview();
      renderReview();
    }
  }

  async function loadAll() {
    await Promise.all([loadOverview(), loadGames(), loadRuns(), loadProjects()]);
    refreshOverview();
    renderTabs();
    await show();
  }

  clear(page,
    h("header.head",
      h("div", h("div.label", "Cheat memory"),
        h("h1", "What it ", h("em", "remembers")),
        h("p.lede", "Game profiles, target facts, recipes, crashes, and lessons that runs wrote down. Memory builds each game from the binaries a run probed, injects a compact game brief, and remembers what a run actually used.")),
      h("div.head-actions",
        h("button.btn.btn-line", { onclick: openPreviewModal }, "What a run sees"),
        h("button.btn.btn-line", { onclick: () => { tab = "playbook"; playbookSelected = null; show(); } }, "Add a note"),
        h("button.btn.btn-quiet", { title: "Delete every memory record, so runs start with no memory", onclick: async () => {
          if (!window.confirm("Clean memory?\n\nThis deletes the memory database: lessons, facts, preferences, game profiles, recipes, project cards, and notes you added. The binary database stays. It cannot be undone.")) return;
          try { toast(await api.memoryWipe()); detail = null; playbookSelected = null; await loadAll(); } catch (e) { toast(errorText(e), true); }
        } }, "Clean memory"))),
    overviewBox,
    tabs,
    body);
  refreshOverview();
  loadAll();
  return page;
}

/** The run view's Memory card: tokens by phase, the game brief, records shown, and candidates. */
export function runMemoryCard(mem: RunMemory | null, written: Memory[]): HTMLElement {
  const phases = mem ? mem.phases.filter((p) => p.injections) : [];
  return h("div.card",
    h("div.card-head", h("h3", "Memory"), h("span.label", mem ? `${mem.total_tokens.toLocaleString()} tokens` : "")),
    phases.length ? h("dl.kv.tok", { style: "padding:calc(12px * var(--space)) 18px" }, phases.map((p) => [h("dt", PHASE_NAMES[p.phase] || p.phase), h("dd", `${p.tokens.toLocaleString()} tokens in ${p.injections}`)])) : null,
    mem && mem.game_brief ? h("div.note", h("div.k", h("span.label", "Game brief"), h("span.mute", { style: "font-size:calc(12.5px * var(--text))" }, `${mem.game_brief.tokens} tokens · ${mem.game_brief.facts} facts · ${mem.game_brief.crashes} crashes`))) : null,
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
