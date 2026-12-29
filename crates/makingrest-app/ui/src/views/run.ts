import { open } from "@tauri-apps/plugin-dialog";
import { api, DraftView, RoleTokens, RunDetail, Task, TokenStats } from "../api";
import { runMemoryCard } from "./memory";
import { Timeline, nowLine, paneGrip, planPanel, setResultReader } from "./steps";
import { h, clear, status, short, when, duration, toast, errorText, count, costText } from "../dom";
import { modelPicker } from "../model-picker";
import { changedGameDir, changedWorkdir, metricRows, resumeBudget, runLabel, runTitle, spentLimits, toolCallTotal, type ResumeChanges, type RunMetrics } from "../run-state.ts";
import { renameBox, renameButton } from "./rename";
import type { Provider } from "../api";
import type { App } from "../main";

// Screenshots come as data URLs, shrunk by the backend to the size they are shown at:
// thumbnails are a few kilobytes and the large view at most 1600 pixels wide. Only the
// most recent are kept. A Map keeps insertion order, so the first key is the oldest.
const shotCache = new Map<string, string>();
const SHOT_CACHE_MAX = 30;
/** Width thumbnails are asked for at: twice what the strip draws, for sharp screens. */
const THUMB_WIDTH = 192;

async function shot(id: string, name: string, maxWidth?: number): Promise<string> {
  const key = `${id}/${name}/${maxWidth ?? "full"}`;
  const cached = shotCache.get(key);
  if (cached !== undefined) return cached;
  const src = await api.screenshot(id, name, maxWidth);
  shotCache.set(key, src);
  while (shotCache.size > SHOT_CACHE_MAX) shotCache.delete(shotCache.keys().next().value!);
  return src;
}

/** How full the conversation is, the tokens the run has burned, and what it did: calls,
 *  compactions, handoffs, and the time it worked. */
function contextCard(t: TokenStats, roles: RoleTokens[], metrics: RunMetrics | undefined): HTMLElement {
  const split = roles.length > 1;
  const sum = (pick: (r: RoleTokens) => number) => roles.reduce((n, r) => n + pick(r), 0);
  const used = split ? sum((r) => r.totals.input + r.totals.output) : t.totals.input + t.totals.output;
  const cost = costText(split ? {
    requests: sum((r) => r.totals.requests),
    cost_micros: sum((r) => r.totals.cost_micros ?? 0),
    unpriced: sum((r) => r.totals.unpriced ?? r.totals.requests),
  } : t.totals);
  // A provider that reports no tokens still leaves calls to count.
  if (!t.totals.requests && !t.context_tokens && !metrics?.model_calls) {
    return h("div.card",
      h("div.card-head", h("h3", "Usage")),
      h("div.empty", "Waiting"));
  }
  const limit = t.context_limit || t.compact_at || 0;
  const pct = limit ? Math.min(100, Math.round((t.context_tokens * 100) / limit)) : 0;
  const mark = t.context_limit && t.compact_at && t.compact_at < t.context_limit
    ? Math.round((t.compact_at * 100) / t.context_limit) : null;
  return h("div.card.ctx",
    h("div.card-head", h("h3", "Usage"), h("span.label", limit ? `${pct}%` : "")),
    h("div.ctx-body",
      limit ? h(`div.ctx-bar${pct >= 85 ? ".hot" : ""}`,
        h("div.fill", { style: `width:${pct}%` }),
        mark !== null ? h("div.mark", { style: `left:${mark}%`, title: `Auto compaction at ${t.compact_at!.toLocaleString()} tokens` }) : null) : null,
      h("div.ctx-line", h("b", count(t.context_tokens)), limit ? ` / ${count(limit)}` : " tokens"),
      h("dl.kv.tok",
        h("dt", "Total"), h("dd", count(used)),
        cost ? h("dt", "Cost") : null, cost ? h("dd", cost) : null,
        metricRows(metrics).map(([label, value]) => [h("dt", label), h("dd", value)]))));
}

function checksCard(tasks: Task[]): HTMLElement {
  const passed = tasks.filter((t) => t.status === "verified").length;
  return h("div.card",
    h("div.card-head", h("h3", "Checks"), h("span.label", tasks.length ? `${passed} of ${tasks.length} passed` : "none")),
    tasks.length
      ? tasks.map((t) => h("div.check",
          h("div.line1", h("span.desc", t.description || `Check #${t.id}`), status(t.status === "verified" ? "verified" : "open")),
          h("div.cmd", t.check),
          t.attempts ? h("div.hint.mute", `${t.attempts} failed attempt${t.attempts === 1 ? "" : "s"}`) : null,
          t.status !== "verified" && t.last_output ? h("pre", { style: "margin:calc(4px * var(--space)) 0 0;max-height:120px;overflow:auto;font-family:var(--mono);font-size:calc(11.5px * var(--text));color:var(--mute);white-space:pre-wrap" }, t.last_output) : null))
      : h("div.empty", "No checks"));
}

export function runView(app: App, id: string): HTMLElement {
  const page = h("div.run-page");
  const bar = h("div.stopbar");
  const body = h("div.page.wide", { style: "padding-top:28px" });
  page.append(bar, body);

  const headBox = h("div");
  // Each executor's chat goes below the planner's, one per executor run.
  const chats = h("div.exec-chats");
  // A call opened in this run reads its whole result from the log. An executor's result
  // is inside the event that carries it.
  setResultReader(async (seq) => {
    const data = await api.eventData(id, seq);
    if (!data) return null;
    const content = data.kind === "tool_result" && data.data ? data.data.content : data.content;
    return content === undefined || content === null ? null : String(content);
  });
  const steps = new Timeline(false, chats, async (executor, text) => {
    try {
      await api.send(id, text, executor);
      toast(`Sent to executor ${executor}. It reads it at its next step.`);
    } catch (e) {
      toast(errorText(e), true);
      throw e; // keeps the text in the executor's box
    }
  }, async (executor) => {
    try {
      toast(await api.stop(id, executor) || `Asked executor ${executor} to stop`);
    } catch (e) {
      toast(errorText(e), true);
      throw e;
    }
  });
  const timeline = steps.el;
  // Which rows show, kept between runs and sessions.
  type Filter = "all" | "steps" | "problems";
  let filter = (localStorage.getItem("trailFilter") as Filter) || "steps";
  let thinkingOpen = localStorage.getItem("trailThinking") === "1";
  steps.setFilter(filter);
  steps.setReasoningOpen(thinkingOpen);
  const filterBox = h("div.trail-filters");
  function renderFilters() {
    const opt = (value: Filter, label: string, title: string) =>
      h(`button.seg${filter === value ? ".on" : ""}`, {
        type: "button", title,
        onclick: () => { filter = value; localStorage.setItem("trailFilter", value); steps.setFilter(value); renderFilters(); },
      }, label);
    clear(filterBox,
      h("div.segs",
        opt("steps", "Steps", "Steps, chat, and checks, without runtime and memory notes"),
        opt("problems", "Problems", "Only failed calls, failed checks, errors, and stuck notes"),
        opt("all", "Everything", "Every event in the log")),
      h(`button.seg.solo${thinkingOpen ? ".on" : ""}`, {
        type: "button", title: "Open the model's reasoning on every step",
        onclick: () => {
          thinkingOpen = !thinkingOpen;
          localStorage.setItem("trailThinking", thinkingOpen ? "1" : "0");
          steps.setReasoningOpen(thinkingOpen);
          renderFilters();
        },
      }, "Thinking"));
  }
  renderFilters();
  const nowBox = h("div.now-box");
  const planBox = h("div.plan-box");
  let planOpen = true;
  let planKey = "";
  function renderPlan() {
    const key = JSON.stringify(steps.plan) + (chats.childElementCount ? "+" : "");
    if (key === planKey) return;
    planKey = key;
    const panel = planPanel(steps.plan, chats.childElementCount ? "Planner's plan" : "Plan") as HTMLDetailsElement | null;
    if (panel) {
      panel.open = planOpen;
      panel.addEventListener("toggle", () => { planOpen = panel.open; });
    }
    clear(planBox, panel);
  }
  const jump = h("button.btn.jump-latest", { type: "button", hidden: true, onclick: () => { trailFollow = true; scrollToLatest(true); showJump(); } }, "Jump to latest");
  const queuedBox = h("div.queued");
  // Above the timeline: that a long run was opened at its newest part, and the way to the rest.
  const skippedBox = h("div");
  const trail = h("div.trail", skippedBox, timeline, queuedBox, jump);
  const side = h("div.stack");
  const sideTabs = h("div.tabs");
  let sideTab = "checks";
  let memStamp = "";
  const contextBox = h("div");
  // Chat box. Messages go to the run the way the person typed them, and a run that has
  // ended is continued with the message.
  const sayInput = h("textarea.say-input", {
    rows: "2", spellcheck: "true",
    placeholder: "Message the run",
    onkeydown: (e: KeyboardEvent) => {
      if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); void send(); }
    },
  }) as HTMLTextAreaElement;
  const sayBtn = h("button.btn.btn-dark", { type: "button", onclick: () => void send() }, "Send") as HTMLButtonElement;
  const composer = h("div.composer", sayInput, sayBtn);
  const shotsBox = h("div.card");
  const checksBox = h("div");
  const memBox = h("div");
  const outputBox = h("div");
  const sidePanels: Record<string, HTMLElement> = { usage: contextBox, checks: checksBox, shots: shotsBox, memory: memBox, output: outputBox };
  function renderSideTabs() {
    clear(sideTabs, Object.entries({ usage: "Usage", checks: "Checks", shots: "Shots", memory: "Memory", output: "Output" }).map(([name, label]) =>
      h(`button${sideTab === name ? ".on" : ""}`, { onclick: () => {
        sideTab = name;
        if (name === "memory") memStamp = "";
        renderSideTabs();
        timer = window.setTimeout(poll, 0);
      } }, label)));
    for (const [name, panel] of Object.entries(sidePanels)) panel.hidden = sideTab !== name;
  }
  side.append(sideTabs, contextBox, checksBox, shotsBox, memBox, outputBox);
  renderSideTabs();
  const trailTitle = h("h3", "Activity");
  // The planner's chat is a pane: its plan stays on top while its trail scrolls, and the
  // bar at its bottom sets its height once executors' chats are below it.
  const plannerPane = h("div.card.trail-card.pane",
    h("div.card-head", trailTitle, filterBox), nowBox, planBox, trail, composer);
  plannerPane.append(paneGrip(plannerPane, "plannerPaneHeight"));
  const column = h("div.chats", plannerPane, chats);
  body.append(headBox, h("div.grid-2", column, side));

  let nextSeq = 0;
  let timer = 0;
  let stamp = "";
  let draft: DraftView | null = null;
  let selected: string | null = null;
  let follow = true;
  let lastScreens = "";
  let detail: RunDetail | null = null;
  let stopping = false;
  // The action trail follows the newest event until the person scrolls up.
  let trailFollow = true;
  const nearBottom = () => trail.scrollHeight - trail.scrollTop - trail.clientHeight < 48;
  function scrollToLatest(smooth = false) {
    trail.scrollTo({ top: trail.scrollHeight, behavior: smooth ? "smooth" : "auto" });
  }
  function showJump() {
    jump.hidden = trailFollow || trail.scrollHeight <= trail.clientHeight + 4;
  }
  let lastTop = 0;
  trail.addEventListener("scroll", () => {
    const top = trail.scrollTop;
    if (nearBottom()) trailFollow = true;
    else if (top < lastTop - 2) trailFollow = false;
    lastTop = top;
    showJump();
  }, { passive: true });

  async function renderShots(screens: string[]) {
    const key = screens.join("|");
    if (key === lastScreens) return;
    lastScreens = key;
    if (!screens.length) {
      clear(shotsBox, h("div.card-head", h("h3", "Screenshots"), h("span.label", "0")));
      return;
    }
    if (follow || !selected || !screens.includes(selected)) selected = screens[screens.length - 1];
    const name = selected;
    const main = h("img.shot-main", { alt: name });
    const enlarge = h("button.shot-open", { type: "button", "aria-label": `Enlarge ${name}` }, main);
    const thumbs = screens.slice(-12);
    // A new screenshot draws the card again, which takes the focused button out of the page.
    const focused = shotsBox.contains(document.activeElement) && document.activeElement!.matches(".shot-open");
    clear(shotsBox,
      h("div.card-head", h("h3", "Screenshots"), h("span.label", `${screens.length}`)),
      enlarge,
      h("div.shot-cap", h("span.mono", selected), h("span", follow ? "following the latest" : h("button.btn.btn-quiet", { onclick: () => { follow = true; lastScreens = ""; renderShots(screens); } }, "Follow latest"))),
      h("div.shots", thumbs.map((n) => {
        const img = h("img", { alt: n });
        shot(id, n, THUMB_WIDTH).then((src) => img.setAttribute("src", src)).catch(() => {});
        return h(`button${n === selected ? ".on" : ""}`, { title: n, onclick: () => { selected = n; follow = n === screens[screens.length - 1]; lastScreens = ""; renderShots(screens); } }, img);
      })));
    if (focused) enlarge.focus({ preventScroll: true });
    const src = await shot(id, name).catch(() => "");
    main.setAttribute("src", src);
    enlarge.addEventListener("click", () => openShot(name, src));
  }

  let closeShot = () => {};
  /** Shows a screenshot over the page. A click anywhere, Close and Escape go back to it. */
  function openShot(name: string, src: string) {
    closeShot();
    const behind = document.getElementById("app");
    // Close needs no handler of its own: its click reaches the box.
    const closeButton = h("button.btn.btn-quiet.lightbox-close", { type: "button" }, "Close");
    const box = h("div.lightbox", { role: "dialog", "aria-modal": "true", "aria-label": `Screenshot ${name}`, onclick: () => closeShot() },
      h("img", { src, alt: name }), closeButton);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); closeShot(); }
      // Close is the only control here, so Tab stays on it.
      else if (e.key === "Tab") { e.preventDefault(); closeButton.focus(); }
    };
    closeShot = () => {
      closeShot = () => {};
      document.removeEventListener("keydown", onKey);
      box.remove();
      behind?.removeAttribute("inert");
      // The card may have been drawn again meanwhile, with a new button.
      shotsBox.querySelector<HTMLElement>(".shot-open")?.focus({ preventScroll: true });
    };
    document.addEventListener("keydown", onKey);
    document.body.append(box);
    behind?.setAttribute("inert", "");
    closeButton.focus({ preventScroll: true });
  }

  // The planner (the only model, without an executor) and the executor can be changed
  // while the run goes or while it is stopped. Each picker is made once and put back into
  // the head each time the head is drawn, which waits while a list is open.
  let pickerProviders: Provider[] = [];
  let pickerSuggestions: string[] = [];
  let pickerLoaded = false;
  function loadPicker() {
    if (pickerLoaded) return;
    pickerLoaded = true;
    Promise.all([api.models(), api.settings()]).then(([models, settings]) => {
      pickerSuggestions = models;
      pickerProviders = settings.providers;
      planner.pick.update();
      executor.pick.update();
    }).catch(() => { pickerLoaded = false; });
  }

  interface Changer {
    pick: ReturnType<typeof modelPicker>;
    /** The spec shown, which is what the person picked while a change is under way. */
    shown: string;
    busy: boolean;
    /** Counts changes made here, so a read that left before one ended does not put the
     *  old model back. */
    changes: number;
    meta(label: string, value: string, changeable: boolean, title: string): HTMLElement;
  }

  function changer(send: (spec: string) => Promise<string>, done: string, keep: (spec: string) => void): Changer {
    const c: Changer = {
      shown: "",
      busy: false,
      changes: 0,
      pick: modelPicker({
        value: "",
        providers: () => pickerProviders,
        suggestions: () => pickerSuggestions,
        extra: () => [c.shown],
        onChange: (spec) => void change(spec),
        // The head waits while the list is open; draw what it held back.
        onClose: () => { if (detail) renderHead(detail); },
      }),
      meta(label, value, changeable, title) {
        if (!changeable) return h("span", h("b", label), value || "?");
        loadPicker();
        if (value && value !== c.shown && !c.busy) {
          c.shown = value;
          c.pick.set(value);
        }
        return h("span.exec-model", { title }, h("b", label), c.pick.el);
      },
    };
    c.pick.el.classList.add("exec-model-pick");
    async function change(spec: string) {
      if (!spec || spec === c.shown || c.busy) { c.pick.set(c.shown); return; }
      c.busy = true;
      c.changes++;
      try {
        toast(await send(spec) || done);
        c.shown = spec;
        keep(spec);
      } catch (e) {
        c.pick.set(c.shown);
        toast(errorText(e), true);
      } finally {
        c.busy = false;
        c.changes++;
        headKey = "";
        if (detail) renderHead(detail);
      }
    }
    return c;
  }

  const planner = changer((spec) => api.setPlanner(id, spec), "Model changed", (spec) => { if (detail) detail.summary.model = spec; });
  const executor = changer((spec) => api.setExecutor(id, spec), "Executor changed", (spec) => { if (detail) detail.summary.executor = spec; });

  // The bar is only rebuilt when what it shows changes, so the step limit box keeps its
  // focus and what the person is typing while the page polls.
  let barKey = "";
  // The head is drawn apart from the bar, and only when what it shows changes, so the
  // executor picker in it is not taken out of the page each second while the run goes.
  let headKey = "";
  let renaming = false;
  /** Counts names saved here, so a read that left before one was saved does not put it back. */
  let renames = 0;
  function rename(nameBox: HTMLElement) {
    if (!detail) return;
    renaming = true;
    clear(nameBox, renameBox(detail.summary, (title) => {
      renaming = false;
      headKey = "";
      if (!detail) return;
      if (title !== undefined) {
        renames++;
        detail.summary.title = title;
        app.refreshSide();
      }
      renderHead(detail);
    }));
  }

  function renderHead(d: RunDetail) {
    renderBar(d);
    const s = d.summary;
    const running = s.live || s.status === "running";
    const key = JSON.stringify([s.goal, s.title, s.model, s.executor, s.workdir, s.game_dir, s.project, s.detail, s.started_ms, running || s.resumable, s.workbench_mode, s.menu_template, s.game, s.profile, s.remote_target, s.remote_game_dir]);
    // Not while the picker is open: taking it out of the page would close what the
    // person is typing into. It is drawn when the list closes. The box for a new name is
    // left alone the same way.
    if (key === headKey || renaming || planner.pick.isOpen() || executor.pick.isOpen()) return;
    headKey = key;
    const name = runTitle(s);
    // A run with a name of its own still has its goal under it.
    const goalNode = name.length > 160 || (s.title && s.goal)
      ? h("details.run-goal",
          h("summary", { title: "Show or hide the full goal" }, h("h1", short(name, 220))),
          h("div.run-goal-full", s.goal))
      : h("h1", name);
    const nameBox: HTMLElement = h("div.run-name", goalNode, renameButton(() => rename(nameBox)));
    const focused = document.activeElement as HTMLElement | null;
    clear(headBox, h("header.head.run-head",
      h("div",
        h("div.label", `Run \u00b7 started ${when(s.started_ms)}`),
        nameBox,
        h("div.meta",
          planner.meta(s.executor ? "Planner" : "Model", s.model, running || s.resumable,
            "Change the model of this conversation. A running run uses it from its next step; a stopped one when resumed."),
          s.executor ? executor.meta("Executor", s.executor, running || s.resumable,
            "Change the executor. A running run hands its next work to it; a stopped one uses it when resumed.") : null,
          h("span", h("b", "Folder"), s.workdir || "?"),
          s.game_dir ? h("span", { title: "The run reads this folder and never changes it" }, h("b", "Game folder"), s.game_dir) : null,
          s.remote_target ? h("span", { title: "open_app may start this program on the paired PC; a resume keeps it" }, h("b", "Paired PC game"), s.remote_target) : null,
          s.remote_game_dir ? h("span", { title: "open_app may start programs in this folder on the paired PC; a resume keeps it" }, h("b", "Paired PC folder"), s.remote_game_dir) : null,
          s.detail ? h("span", h("b", "Note"), short(s.detail, 160)) : null))));
    // The pickers are put back, but being taken out cost them the focus.
    if (focused && headBox.contains(focused)) focused.focus({ preventScroll: true });
  }

  function renderBar(d: RunDetail) {
    const s = d.summary;
    const running = s.live || s.status === "running";
    const m = s.metrics;
    // Time spent working: the hours a stopped run waited for its resume are not its own.
    const active = duration(m.active_ms + (running ? Math.max(0, Date.now() - s.last_event_ms) : 0));
    const key = JSON.stringify([running, s.status, s.end, s.id, m.steps, toolCallTotal(m), active,
      s.resumable, s.max_steps, s.max_wall_secs, s.game_dir, s.workdir, stopping, d.run_dir]);
    if (key === barKey) return;
    barKey = key;
    clear(bar,
      h("div", { style: "display:flex;gap:calc(18px * var(--space));align-items:center;min-width:0" },
        status(running ? "running" : s.status, runLabel(s)),
        h("span.mono.mute", s.id),
        h("span.mute", `${m.steps}${s.max_steps ? ` of ${s.max_steps}` : ""} steps \u00b7 ${toolCallTotal(m)} \u00b7 ${active}`)),
      h("div.head-actions",
        h("button.btn.btn-quiet", { onclick: () => api.openFolder(d.run_dir).catch((e) => toast(errorText(e), true)) }, "Folder"),
        h("button.btn.btn-quiet", {
          type: "button",
          disabled: running,
          title: running ? "Stop the run first" : "Delete this run and its folder; memory stays",
          onclick: () => void deleteThis(),
        }, "Delete"),
        resumeControls(s, running),
        resumeOptions(s, running),
        running ? h("button.btn.btn-stop", { onclick: stop, disabled: stopping }, stopping ? "Stopping\u2026" : "Stop") : null));
  }

  // Resume lets the person set the run's limits, which count the whole run. The step limit
  // is prefilled with the current one. A limit that is used up is asked for beside Resume
  // and left empty, since the run needs a larger one and only the person can say how much.
  let resumeSteps = "";
  let resumeTime = "";
  let resumeFor = "";
  // The game folder to resume with, starting from the one the run has.
  let resumeGame = "";
  let resumeGameFor: string | null = null;
  // The work folder, the same way.
  let resumeWork = "";
  let resumeWorkFor: string | null = null;
  let limitInputs: Partial<Record<"steps" | "time", HTMLInputElement>> = {};
  function limitField(kind: "steps" | "time", s: RunDetail["summary"], spent: boolean): HTMLElement {
    const steps = kind === "steps";
    const label = steps ? (spent ? "New step limit" : "Step limit") : spent ? "New time limit" : "Time limit";
    const input = h("input", {
      ...(steps ? { type: "number", min: String(s.metrics.steps + 1) } : { type: "text" }),
      value: steps ? resumeSteps : resumeTime,
      placeholder: spent ? `over ${steps ? s.metrics.steps : duration(s.metrics.active_ms)}`
        : steps ? "50" : s.max_wall_secs ? duration(s.max_wall_secs * 1000) : "30m",
      title: `Counts the whole run: ${steps ? `${s.metrics.steps} steps` : duration(s.metrics.active_ms)} used so far`,
      oninput: (e: Event) => {
        const value = (e.target as HTMLInputElement).value;
        if (steps) resumeSteps = value; else resumeTime = value;
      },
      onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter") { e.preventDefault(); void resume(null); } },
    }) as HTMLInputElement;
    limitInputs[kind] = input;
    return h("label.resume-limit", h("span", label), input);
  }

  /** The game folder, which a stopped run can change or go on without. */
  function gameField(s: RunDetail["summary"]): HTMLElement {
    const stored = s.game_dir || "";
    if (resumeGameFor !== stored) { resumeGameFor = stored; resumeGame = stored; }
    const input = h("input.mono.resume-game", {
      type: "text", value: resumeGame, placeholder: "none",
      title: "The run reads this folder and never changes it. Leave it empty to resume without one.",
      oninput: (e: Event) => { resumeGame = (e.target as HTMLInputElement).value; },
      onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter") { e.preventDefault(); void resume(null); } },
    }) as HTMLInputElement;
    return h("div.resume-limit", h("span", "Game folder (read only)"), input,
      h("button.btn.btn-line", { type: "button", onclick: async () => {
        const f = await open({ directory: true, multiple: false, defaultPath: resumeGame || s.workdir });
        if (typeof f === "string") { resumeGame = f; input.value = f; }
      } }, "Browse"));
  }

  /** The folder the run works in, which a stopped run can change. */
  function workField(s: RunDetail["summary"]): HTMLElement {
    const stored = s.workdir || "";
    if (resumeWorkFor !== stored) { resumeWorkFor = stored; resumeWork = stored; }
    const input = h("input.mono.resume-work", {
      type: "text", value: resumeWork, placeholder: stored || "unchanged",
      title: "The run works in this folder from now on. No files are moved. Leave it empty to keep the one it has.",
      oninput: (e: Event) => { resumeWork = (e.target as HTMLInputElement).value; },
      onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter") { e.preventDefault(); void resume(null); } },
    }) as HTMLInputElement;
    return h("div.resume-limit", h("span", "Work folder"), input,
      h("button.btn.btn-line", { type: "button", onclick: async () => {
        const f = await open({ directory: true, multiple: false, defaultPath: resumeWork || s.workdir });
        if (typeof f === "string") { resumeWork = f; input.value = f; }
      } }, "Browse"));
  }

  /** The changes the person asked for, or null after saying what is missing. */
  function askedChanges(): ResumeChanges | null {
    if (!detail) return {};
    const asked = resumeBudget(detail.summary, resumeSteps, resumeTime);
    if ("budget" in asked) {
      const gameDir = resumeGameFor === null ? undefined : changedGameDir(detail.summary.game_dir, resumeGame);
      const workdir = resumeWorkFor === null ? undefined : changedWorkdir(detail.summary.workdir, resumeWork);
      return { ...asked.budget, ...(gameDir === undefined ? {} : { gameDir }), ...(workdir === undefined ? {} : { workdir }) };
    }
    toast(asked.error, true);
    const input = limitInputs[asked.field];
    const fold = input?.closest("details");
    if (fold) fold.open = true;
    input?.focus();
    return null;
  }

  function resumeControls(s: RunDetail["summary"], running: boolean): HTMLElement[] {
    limitInputs = {};
    if (!s.resumable || running) return [];
    const spent = spentLimits(s);
    const key = JSON.stringify([s.max_steps, s.max_wall_secs, spent]);
    if (resumeFor !== key) {
      resumeFor = key;
      resumeSteps = s.max_steps && !spent.steps ? String(s.max_steps) : "";
      resumeTime = "";
    }
    return [
      ...(spent.steps ? [limitField("steps", s, true)] : []),
      ...(spent.time ? [limitField("time", s, true)] : []),
      h("button.btn.btn-line", { onclick: () => resume(null) }, "Resume")];
  }

  function resumeOptions(s: RunDetail["summary"], running: boolean): HTMLElement | null {
    if (!s.resumable && !running) return null;
    const spent = spentLimits(s);
    return h("details.more.resume-options",
      h("summary", "Options"),
      h("div.more-body.head-actions",
        s.resumable && !running && !spent.steps ? limitField("steps", s, false) : null,
        s.resumable && !running && !spent.time ? limitField("time", s, false) : null,
        s.resumable && !running ? workField(s) : null,
        s.resumable && !running ? gameField(s) : null,
        s.resumable && !running ? h("button.btn.btn-line", { onclick: () => resume(true) }, "With control") : null,
        s.resumable && !running ? h("button.btn.btn-line", { onclick: () => resume(false) }, "Without control") : null,
        h("button.btn.btn-line", { onclick: () => compact(running) }, "Compact")));
  }

  async function resume(control: boolean | null) {
    const changes = askedChanges();
    if (!changes) return;
    try {
      await api.resume(id, control, changes);
      toast("Run resumed");
      app.refreshSide();
      startOver();
    } catch (e) {
      toast(errorText(e), true);
    }
  }
  let sending = false;
  async function send() {
    const text = sayInput.value.trim();
    if (!text || sending) return;
    // A message continues a run that is not going, with the same changes as Resume.
    const s = detail?.summary;
    const changes = s && !s.live && s.status !== "running" ? askedChanges() : {};
    if (!changes) return;
    sending = true;
    sayBtn.disabled = true;
    try {
      const r = await api.send(id, text, undefined, changes);
      sayInput.value = "";
      toast(r.continued ? "The run was not going, so it continues with your message" : "Sent. The run reads it at its next step");
      if (r.continued) app.refreshSide();
      trailFollow = true;
      void poll();
    } catch (e) {
      toast(errorText(e), true);
    } finally {
      sending = false;
      sayBtn.disabled = false;
      sayInput.focus();
    }
  }
  async function compact(running: boolean) {
    try {
      await api.compact(id);
      toast(running
        ? "The run compacts its conversation at its next step"
        : "The run compacts its conversation as soon as you resume it");
    } catch (e) {
      toast(errorText(e), true);
    }
  }
  async function stop() {
    stopping = true;
    if (detail) renderHead(detail);
    try {
      toast(await api.stop(id) || "Asked the run to stop");
    } catch (e) {
      stopping = false;
      toast(errorText(e), true);
    }
  }

  async function deleteThis() {
    const s = detail?.summary;
    if (!s || s.live || s.status === "running") return;
    const name = short(runTitle(s), 80);
    if (!window.confirm(`Delete run "${name}"? This removes its run folder, executor folders, and task rows; memory stays.`)) return;
    try {
      await api.deleteRun(id);
      toast("Run deleted");
      app.refreshSide();
      app.go({ view: "runs" });
    } catch (e) {
      toast(errorText(e), true);
    }
  }

  /** The Now line and the card for the reply being written. */
  function renderLive() {
    const s = detail?.summary;
    const running = !!s && (s.live || s.status === "running");
    // A run that died mid reply can leave its draft behind.
    steps.showDraft(running ? draft : null);
    // The planner's Now line is about the planner. While it waits on executors, it says so;
    // what each one is doing, those in the background too, is on its own chat's Now line.
    const pending = running ? steps.running() : null;
    const working = steps.waitedFor();
    const handingOff = chats.childElementCount > 0 && pending?.executor !== undefined && working.length > 0;
    clear(nowBox, !s ? null : handingOff
      ? h("div.now", h("span.now-dot"), h("span.now-what",
          working.length === 1 ? `Waiting on executor ${working[0]}` : `Waiting on executors ${working.join(", ")}`),
          h("span.now-detail", "Each one's progress is in its own chat below."))
      : nowLine({
          running, stopping, status: runLabel(s), detail: s.detail, pending,
          draft: running && !draft?.executor ? draft : null, lastEventMs: steps.lastEventMs, step: steps.lastStep,
        }));
    steps.paintNows(running, stopping, running ? draft : null);
    if (trailFollow) scrollToLatest();
    showJump();
  }
  // Elapsed times on the Now line move on their own, but only for a run that is going and
  // a window someone can see; anything else is redrawn when a poll brings news.
  const ticker = window.setInterval(() => {
    const s = detail?.summary;
    if (s && !document.hidden && (s.live || s.status === "running")) renderLive();
  }, 1000);

  // One poll at a time. A poll asked for while one is in flight runs right after it, so
  // two polls never read from the same sequence number and add the same rows twice.
  let inFlight = false;
  let again = false;
  let left = false;
  /** Reads the run again from the start of what is shown. */
  function startOver() {
    Timeline.keepAll = wholeRun;
    generation++; nextSeq = 0; steps.reset(); clear(skippedBox); planKey = ""; trailFollow = true; barKey = ""; headKey = ""; void poll();
  }
  // A long run opens at its newest events, read from the end of its log, so it shows at
  // once however long it has gone on. The whole run is a click away.
  const OPEN_TAIL = 3000;
  let wholeRun = false;
  Timeline.keepAll = false;
  Timeline.loadWhole = () => { wholeRun = true; startOver(); };
  function showSkipped(skipped: number, shown: number) {
    clear(skippedBox, h("div.notice.skipped",
      h("span", `Showing the newest ${shown.toLocaleString()} of ${(skipped + shown).toLocaleString()} events, so this long run opens quickly. `),
      h("button.btn.btn-line", { type: "button", onclick: () => { wholeRun = true; startOver(); } }, "Load the whole run")));
  }
  // Bumped when the timeline starts over, so a reply to an older request is dropped.
  let generation = 0;
  /** Events added before the window is let go to draw. */
  const LOAD_SLICE = 250;
  async function poll() {
    if (left) return;
    clearTimeout(timer);
    if (inFlight) { again = true; return; }
    inFlight = true;
    let ok = false;
    try {
      ok = await pollOnce();
    } finally {
      inFlight = false;
    }
    if (again && !left) { again = false; void poll(); return; }
    if (ok) void watch();
  }

  // After each read the page waits for the run to change, rather than asking every
  // second. A change to the reply being written fetches only that.
  let watchToken = 0;
  async function watch() {
    if (left) return;
    const token = ++watchToken;
    try {
      const next = await api.watch(id, stamp);
      if (left || token !== watchToken) return;
      const [events, , inbox, , title] = stamp.split("/");
      const [events2, , inbox2, , title2] = next.split("/");
      if (next !== stamp && events === events2 && inbox === inbox2 && title === title2) {
        const r = await api.draft(id);
        if (left || token !== watchToken) return;
        stamp = r.stamp;
        draft = r.draft;
        renderLive();
        void watch();
        return;
      }
      // Something else changed, or a while passed with nothing, which also catches a
      // process that ended without writing anything.
      void poll();
    } catch {
      if (left || token !== watchToken) return;
      timer = window.setTimeout(poll, 4000);
    }
  }

  async function pollOnce(): Promise<boolean> {
    try {
      const asked = generation;
      const changesAsked = [planner.changes, executor.changes];
      const renamesAsked = renames;
      const d = await api.run(id, nextSeq, nextSeq === 0 && !wholeRun ? OPEN_TAIL : undefined);
      if (left) return false;
      if (asked !== generation) { again = true; return false; }
      // Read before a change made here ended: what the person picked is newer.
      if ((changesAsked[0] !== planner.changes || planner.busy) && planner.shown) {
        d.summary.model = planner.shown;
      }
      if ((changesAsked[1] !== executor.changes || executor.busy) && d.summary.executor && executor.shown) {
        d.summary.executor = executor.shown;
      }
      if (renamesAsked !== renames && detail) d.summary.title = detail.summary.title;
      detail = d;
      stamp = d.stamp;
      draft = d.draft;
      steps.delegated = d.summary.metrics.delegated_tool_calls > 0;
      // A long run arrives a page at a time. Its events are added in slices with the
      // window let go between them, so it stays responsive and draws as it fills in.
      if (d.more || d.events.length > LOAD_SLICE) steps.loading = true;
      // Opened at the newest part: the plan and the open executors from before it first.
      if (nextSeq === 0 && d.skipped) {
        for (const e of d.context ?? []) steps.add(e);
        nextSeq = d.skipped;
        showSkipped(d.skipped, d.events.length);
      }
      let added = 0;
      for (const e of d.events) {
        if (e.seq < nextSeq) continue;
        steps.add(e);
        nextSeq = e.seq + 1;
        if (++added % LOAD_SLICE === 0) {
          await new Promise((done) => setTimeout(done, 0));
          if (left) return false;
          if (asked !== generation) { again = true; return false; }
        }
      }
      if (!d.more && steps.loading) steps.finishLoading();
      if (steps.empty) {
        if (!timeline.querySelector(":scope > .empty")) {
          timeline.prepend(h("div.empty", h("div.big", "Waiting for the first step"), "The model is being called."));
        }
      } else timeline.querySelector(":scope > .empty")?.remove();
      const running = d.summary.live || d.summary.status === "running";
      if (!running) stopping = false;
      renderHead(d);
      clear(contextBox, contextCard(d.summary.tokens, d.summary.roles || [], d.summary.metrics));
      trailTitle.textContent = chats.childElementCount ? "Planner" : "Activity";
      if (d.more) trailTitle.textContent += ` \u00b7 loading, ${nextSeq.toLocaleString()} events so far`;
      column.classList.toggle("has-exec", chats.childElementCount > 0);
      page.classList.toggle("has-exec", chats.childElementCount > 0);
      renderPlan();
      clear(queuedBox, d.queued.map((q) => h("div.chat.you.waiting", h("div.bubble",
        h("div.who", "You \u00b7 waiting for the next step"), h("div.text", q.text)))));
      sayInput.placeholder = running ? "Message the run" : "Continue the run";
      clear(checksBox, checksCard(d.tasks));
      if (sideTab === "shots") renderShots(d.screens);
      renderLive();
      // Read the next page straight away; memory and the output wait for the last one.
      if (d.more) { again = true; return true; }
      if (sideTab === "memory" && memStamp !== stamp) {
        const mem = await api.memoryRun(id).catch(() => null);
        if (left) return false;
        clear(memBox, runMemoryCard(mem, d.memory));
        memStamp = stamp;
      }
      if (sideTab === "output") {
        clear(outputBox, !running && d.output && d.output.trim()
          ? h("div.card", h("div.card-head", h("h3", "Output")), h("pre", { style: "margin:0;padding:calc(14px * var(--space)) 18px;font-family:var(--mono);font-size:calc(12.5px * var(--text));white-space:pre-wrap;color:var(--ink-3);max-height:260px;overflow:auto" }, d.output.split("\n").slice(-30).join("\n")))
          : null);
      }
      return true;
    } catch (e) {
      if (left) return false;
      if (!renaming) {
        clear(headBox, h("div.notice.err", errorText(e)));
        headKey = "";
      }
      barKey = "";
      timer = window.setTimeout(poll, 4000);
      return false;
    }
  }

  app.onLeave(() => { left = true; closeShot(); clearTimeout(timer); clearInterval(ticker); });
  poll();
  return page;
}
