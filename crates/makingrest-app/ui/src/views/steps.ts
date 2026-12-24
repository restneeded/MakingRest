// The run's timeline as one card per step. A step card holds what the model thought, what
// it said, and each tool call with its result on one line, so following a run means
// reading down the cards rather than matching calls to results across separate rows.
//
// When the run's model plans and hands work to executors, the planner's timeline is its own
// chat, and each executor gets a chat of its own below it, with its own plan on top: two
// executors working side by side are two chats. The `delegate` call in the planner's chat
// links to the chats it started.
import type { DraftView, PlanStep, RunEvent } from "../api";
import { h, clear, short, duration, count, dollars } from "../dom";
import { endLabel } from "../run-state.ts";

/** Reads the whole of a long tool result when its call is opened; the run view sets it.
 *  A page of events carries only the start of each result, so a long run's output is
 *  not all held here at once. */
let readResult: ((seq: number) => Promise<string | null>) | null = null;
export function setResultReader(read: typeof readResult) { readResult = read; }

/** What a row is about, for the filters. */
type Category = "step" | "chat" | "check" | "runtime" | "memory" | "milestone";

interface CallSlot {
  key: string;
  step: number;
  name: string;
  args: any;
  rawArgs: string;
  startedMs: number | null;
  endedMs: number | null;
  ok: boolean | null;
  /** The result as the page of events carried it: a preview when it is long. */
  result: string;
  /** How long the whole result is, when `result` is only its start. */
  resultChars: number;
  /** The event the result is in, to read the whole of it when the call is opened. */
  resultSeq: number;
  /** The whole result, once read, while the call is open. */
  full: string | null;
  desktop: any | null;
  /** The executor runs a `delegate` or `delegate_parallel` call started. */
  handoffs: Handoff[];
  el: HTMLDetailsElement;
  state: HTMLElement;
  gist: HTMLElement;
  body: HTMLElement;
  card: StepCard;
}

interface StepCard {
  step: number;
  el: HTMLElement;
  calls: HTMLElement;
  slots: CallSlot[];
}

/** One executor run: its own chat, linked from the call that started it. */
interface Handoff {
  number: number;
  /** What the planner asked it to do, in a line. */
  task: string;
  model: string;
  end: string | null;
  timeline: Timeline;
  /** Its chat: a pane of its own below the planner's, or nested under the call. */
  el: HTMLElement;
  /** Opens or folds its chat. */
  setOpen: (open: boolean) => void;
  /** Takes its chat out of the column, or puts it back. */
  show: (shown: boolean) => void;
  head: HTMLElement;
  /** Its plan, on top of its chat. */
  planBox: HTMLElement | null;
  planKey: string;
  /** Its scrolling trail, which follows the newest step until scrolled up. */
  trail: HTMLElement | null;
  /** The line in the planner's chat that opens it. */
  link: HTMLElement | null;
  /** Its message box, closed once it has ended. */
  input: HTMLTextAreaElement | null;
  /** Its own Now line: what this executor is doing right now. */
  now: HTMLElement | null;
  /** Stops this executor alone, shown while it works in a live run. */
  stopBtn: HTMLButtonElement | null;
  /** Its stop was asked for and it has not ended yet. */
  stopping: boolean;
}

/** Work handed out in the background. The planner goes on while its executors work, so
 *  what the planner does next says nothing about them: only their own ends, the end of the
 *  job, and the end of the run do. */
interface Job {
  executors: number[];
  /** The call that handed it out, when that is in view. */
  slot: CallSlot | null;
}

/** The pending call the Now line talks about. `executor` is set when an executor runs it. */
export interface Running {
  name: string; label: string; startedMs: number; step: number;
  executor?: number;
  /** For a handoff still waiting on the executor's model: its last step. */
  executorStep?: number;
}

function parseArgs(raw: unknown): any {
  if (raw && typeof raw === "object") return raw;
  try { return JSON.parse(String(raw || "{}")); } catch { return {}; }
}

/** The one argument that says what a call is doing, such as a command or a path. */
export function callLabel(name: string, args: any): string {
  const pick = (...keys: string[]) => {
    for (const k of keys) if (typeof args?.[k] === "string" && args[k].trim()) return args[k];
    return "";
  };
  if (name === "update_plan" && Array.isArray(args?.steps)) {
    return `${args.steps.length} step${args.steps.length === 1 ? "" : "s"}: ${args.steps.map((s: any) => s?.title).filter(Boolean).join("; ")}`.slice(0, 160);
  }
  if (name === "github") {
    return short([args?.action, args?.number ? `#${args.number}` : "", pick("title", "query", "path", "ref", "repo")].filter(Boolean).join(" "), 160);
  }
  if (name.startsWith("git_")) {
    const paths = Array.isArray(args?.paths) ? args.paths.join(", ") : "";
    return short([args?.action, pick("message", "name", "base", "ref", "path", "grep", "branch"), paths].filter(Boolean).join(" "), 160);
  }
  const named = pick("command", "path", "query", "url", "task", "question", "summary", "note", "text", "app", "title", "key", "target");
  if (named) return short(named, 160);
  if (name === "verify" && args?.task !== undefined) return `check #${args.task}`;
  const rest = JSON.stringify(args ?? {});
  return rest === "{}" ? "" : short(rest, 160);
}

/** The first line of a result worth showing next to its call. */
function firstLine(text: string): string {
  const line = (text || "").split("\n").map((l) => l.trim()).find(Boolean) || "";
  return short(line, 140);
}

function lines(text: string, prefix: string, cls: string): HTMLElement[] {
  return String(text ?? "").split("\n").map((l) => h(`div.${cls}`, prefix + l));
}

/** What a call asked for, shown when its row is opened. Edits show as a diff. */
function argsView(name: string, args: any, raw: string): HTMLElement {
  if (name === "edit_file" && typeof args.old_text === "string") {
    return h("div.diff",
      h("div.diff-path", args.path || ""),
      ...lines(args.old_text, "- ", "del"),
      ...lines(args.new_text ?? "", "+ ", "add"),
      args.replace_all ? h("div.diff-note", "every match replaced") : null);
  }
  if (name === "write_file" && typeof args.content === "string") {
    const n = args.content.split("\n").length;
    return h("div.diff",
      h("div.diff-path", `${args.path || ""} · ${n} line${n === 1 ? "" : "s"} written`),
      ...lines(args.content, "+ ", "add"));
  }
  if (name === "shell" && typeof args.command === "string") return h("pre.cmd", args.command);
  const text = Object.keys(args || {}).length ? JSON.stringify(args, null, 2) : raw;
  return text && text !== "{}" ? h("pre", text) : h("div.hint", "No arguments.");
}

/** Rows kept in the page for the run's own timeline and for each executor's. */
const ROWS_KEPT = 1500;
const NESTED_ROWS_KEPT = 500;
/** Rows a finished executor's chat keeps in the page. */
const ENDED_ROWS_KEPT = 100;
/** Rows `Show earlier` puts back at a time. */
const EARLIER_BATCH = 500;
/** Rows kept out of the page, ready to be put back, before the oldest are let go. A row
 *  out of the page still holds its memory, and a run that grows by tens of thousands of
 *  events while it is watched would otherwise hold every one. */
const HIDDEN_KEPT = 3000;
const NESTED_HIDDEN_KEPT = 1000;

export class Timeline {
  readonly el: HTMLElement;
  private cards = new Map<number, StepCard>();
  private slots = new Map<string, CallSlot>();
  private handoffs = new Map<number, Handoff>();
  /** The background jobs, by id. */
  private jobs = new Map<string, Job>();
  private ghost: HTMLElement | null = null;
  private reasoningOpen = false;
  /** When the newest event was written. */
  lastEventMs = 0;
  /** The newest step the model has replied for. */
  lastStep = 0;
  /** The plan as the newest plan event has it, when the run has one. */
  plan: PlanStep[] | null = null;
  /** Whether executors made some of the run's tool calls. The run view sets it, since a long
   *  run opened at its newest part does not load the executors that ended before it. */
  delegated = false;

  private filter: "all" | "steps" | "problems" = "steps";
  /** Set while a long run's history is read in. Executor chats are then neither measured
   *  nor repainted for every event, which made opening a long run lay the page out again
   *  for each of thousands of events; `finishLoading` does it once at the end. */
  loading = false;
  private unpainted = new Set<Handoff>();
  /** Rows taken out of the page, oldest first, once it held more than `keep`. A run with
   *  tens of thousands of events made the window slow to lay out and to update. They are
   *  still kept up to date, and `Show earlier` puts them back. */
  private hidden: HTMLElement[] = [];
  private keep: number;
  private earlier: HTMLElement | null = null;
  /** Rows let go for good, past `HIDDEN_KEPT`. */
  private dropped = 0;
  /** Set while the person asked for the whole run, so no row is let go. */
  static keepAll = false;
  /** Reads the whole run again, for the note on rows let go. */
  static loadWhole: (() => void) | null = null;

  /** `nested` is an executor's timeline. `chats`, for the planner's, is where each
   *  executor's chat goes; without it they sit under the calls that started them. `say`
   *  sends the person's message to one executor, and `halt` stops one, leaving the
   *  planner and the others going. */
  constructor(
    private readonly nested = false,
    private readonly chats: HTMLElement | null = null,
    private readonly say: ((executor: number, text: string) => Promise<void>) | null = null,
    private readonly halt: ((executor: number) => Promise<void>) | null = null,
  ) {
    this.el = h(nested ? "div.timeline.nested" : "div.timeline");
    this.keep = nested ? NESTED_ROWS_KEPT : ROWS_KEPT;
  }

  /** The executors' runs, oldest first, for the plans panel. */
  executors(): { number: number; task: string; end: string | null; plan: PlanStep[] | null }[] {
    return [...this.handoffs.values()].map((x) => ({ number: x.number, task: x.task, end: x.end, plan: x.timeline.plan }));
  }

  reset() {
    this.unpainted.clear();
    this.cards.clear();
    this.slots.clear();
    this.handoffs.clear();
    this.jobs.clear();
    this.ghost = null;
    this.hidden = [];
    this.dropped = 0;
    this.earlier = null;
    this.keep = this.nested ? NESTED_ROWS_KEPT : ROWS_KEPT;
    this.lastEventMs = 0;
    this.lastStep = 0;
    this.plan = null;
    clear(this.el);
    if (this.chats) clear(this.chats);
  }

  get empty(): boolean {
    return !this.hidden.length && !this.el.querySelector(".step-card, .ev, .chat");
  }

  /** Opens or closes every reasoning section, including those of steps still to come. */
  setReasoningOpen(open: boolean) {
    this.reasoningOpen = open;
    this.el.querySelectorAll<HTMLDetailsElement>("details.reasoning").forEach((d) => { d.open = open; });
    for (const row of this.hidden) row.querySelectorAll<HTMLDetailsElement>("details.reasoning").forEach((d) => { d.open = open; });
    for (const handoff of this.handoffs.values()) handoff.timeline.setReasoningOpen(open);
  }

  setFilter(filter: "all" | "steps" | "problems") {
    this.filter = filter;
    this.el.dataset.filter = filter;
    for (const handoff of this.handoffs.values()) handoff.timeline.setFilter(filter);
  }

  /** The executors still working, by number. */
  working(): number[] {
    return [...this.handoffs.values()].filter((x) => !x.end).map((x) => x.number);
  }

  /** Those of them the planner waits for: not the ones in the background. */
  waitedFor(): number[] {
    return this.working().filter((n) => !this.jobOf(n));
  }

  /** Paints each executor chat's own Now line from its own calls and its own draft. */
  paintNows(running: boolean, stopping: boolean, draft: DraftView | null) {
    for (const x of this.handoffs.values()) {
      if (x.stopBtn) {
        x.stopBtn.hidden = !!x.end || !running || stopping;
        x.stopBtn.disabled = x.stopping;
        x.stopBtn.textContent = x.stopping ? "Stopping\u2026" : "Stop";
      }
      if (!x.now) continue;
      if (x.end || !running) { clear(x.now); continue; }
      clear(x.now, nowLine({
        running, stopping: stopping || x.stopping, status: "running", detail: null, pending: x.timeline.running(),
        draft: draft && draft.executor === x.number ? { ...draft, executor: undefined } : null,
        lastEventMs: x.timeline.lastEventMs, step: x.timeline.lastStep,
      }));
    }
  }

  /** The newest call that has started and has no result yet. During a handoff, the
   *  executor's own running call when it has one. */
  running(): Running | null {
    let found: CallSlot | null = null;
    for (const slot of this.slots.values()) {
      if (slot.startedMs !== null && slot.ok === null && (!found || slot.startedMs >= found.startedMs!)) found = slot;
    }
    if (!found) return null;
    const own: Running = { name: found.name, label: callLabel(found.name, found.args), startedMs: found.startedMs!, step: found.step };
    if (!found.handoffs.length) return own;
    let inner: Running | null = null;
    for (const handoff of found.handoffs) {
      const r = handoff.timeline.running();
      if (r && (!inner || r.startedMs >= inner.startedMs)) inner = { ...r, executor: handoff.number };
    }
    if (inner) return inner;
    const first = found.handoffs.find((x) => !x.end) ?? found.handoffs[0];
    return { ...own, executor: first.number, executorStep: first.timeline.lastStep };
  }

  add(e: RunEvent) {
    this.lastEventMs = Math.max(this.lastEventMs, e.at_ms);
    const d = e.data || {};
    // The planner waits while a handoff is out, so its next step or a resume means no such
    // executor is still working, even one whose process died before it could log its end.
    // One in the background works on through both, and only the end of the run ends it too.
    if (!this.nested && (e.kind === "model_message" || e.kind === "run_resumed")) {
      this.endOpenExecutors((n) => !this.jobOf(n));
    } else if (!this.nested && e.kind === "run_ended") {
      this.endOpenExecutors(() => true);
    }
    switch (e.kind) {
      case "model_message": return this.addStep(e, d);
      case "executor": return this.addExecutor(e, d);
      case "plan":
        // The plan panel shows it; the update_plan call is already in its step card.
        this.plan = Array.isArray(d.steps) ? d.steps : null;
        return;
      case "tool_call": {
        const slot = this.slot(d.step, d.id);
        if (!slot) return this.row(e, "step", "", `Call ${d.name || ""}`, h("pre", short(String(d.arguments || ""), 600)));
        slot.startedMs = e.at_ms;
        this.paint(slot);
        return;
      }
      case "tool_result": {
        const slot = this.slot(d.step, d.id);
        // Handed out in the background: this is only its start, and its executors' chats
        // open under this call as they report.
        if (d.background === true && Array.isArray(d.executors)) this.noteJob(d.job, d.executors, slot);
        if (!slot) {
          const more = Number(d.content_chars) > 0 ? `\n[${count(Number(d.content_chars))} characters in all]` : "";
          return this.row(e, "step", d.ok === false ? ".bad.problem" : "", `${d.ok === false ? "Error" : "Result"} ${d.name || ""}`,
            h("pre", String(d.content || "") + more));
        }
        slot.ok = d.ok !== false;
        slot.result = String(d.content ?? "");
        slot.resultChars = Number(d.content_chars) || 0;
        slot.resultSeq = e.seq;
        slot.full = null;
        slot.endedMs = e.at_ms;
        if (slot.startedMs === null) slot.startedMs = e.at_ms;
        if (!slot.ok) {
          slot.card.el.classList.add("has-error", "problem");
        }
        // Once the executors have reported, their chats fold away.
        for (const handoff of slot.handoffs) {
          handoff.setOpen(false);
          this.paintHandoff(handoff);
        }
        this.paint(slot);
        return;
      }
      case "desktop": {
        const card = this.cards.get(d.step);
        const slot = card?.slots.find((s) => s.name === d.tool && !s.desktop) ?? null;
        if (slot) {
          slot.desktop = d;
          this.paint(slot);
          return;
        }
        const state = d.stopped ? "stopped" : d.refused ? "refused" : d.ok ? (d.screen_changed === false ? "done, nothing changed" : "done") : "failed";
        const bad = d.refused || d.stopped || d.ok === false;
        return this.row(e, "step", bad ? ".bad.problem" : "", `Desktop ${d.tool || ""}: ${state}`,
          d.reason ? h("div.text", String(d.reason)) : d.action ? h("div.text.mono", short(String(d.action), 240)) : null);
      }
      case "user_message": {
        if (typeof d.say === "string") {
          return this.put(h("div.chat.you.cat-chat", h("div.bubble", h("div.who", "You"), h("div.text", d.say))));
        }
        const from = d.from || "user";
        const text = String(d.text || "");
        if (from === "runtime" || from === "system") {
          return this.row(e, "runtime", "", "Runtime", h("details.note", h("summary", short(text, 180)), h("pre", text)));
        }
        if (this.nested && from === "user") {
          // The executor's goal is the planner's task, already in the delegate call.
          return this.row(e, "runtime", "", "Task", h("details.note", h("summary", short(text, 180)), h("pre", text)));
        }
        return this.row(e, "milestone", ".goal", from === "user" ? "Goal" : from, h("div.text", text));
      }
      case "run_started":
        // An executor's own timeline opens with the steps it got before its planner checks in.
        if (this.nested) {
          return d.max_steps ? this.row(e, "milestone", "", `Executor started with a step limit of ${d.max_steps}`,
            h("div.text", "Its planner checks in when they are used.")) : undefined;
        }
        return this.row(e, "milestone", ".good", "Run started",
          h("div.text", d.executor ? `Planner ${d.model || "?"}, executor ${d.executor}, in ${d.workdir || "?"}` : `Model ${d.model || "?"} in ${d.workdir || "?"}`));
      case "run_resumed":
        return this.row(e, "milestone", ".good", `Resumed, session ${d.session ?? ""}`, h("div.text", `Model ${d.model || "?"} after ${d.steps ?? 0} steps`));
      case "run_ended": {
        const good = d.end === "verified" || d.end === "finished";
        // One that needs a person's look did not fail, but belongs with what to look at.
        const cls = good ? ".good" : d.end === "needs_review" ? ".problem" : ".bad.problem";
        // The log counts the planner's own calls here; the top bar counts the whole run's.
        const whose = !this.nested && (this.delegated || this.handoffs.size) ? " by the planner" : "";
        return this.row(e, "milestone", cls, `${this.nested ? "Executor run" : "Run"} ended: ${endLabel(String(d.end || "")).toLowerCase()}`,
          h("div.text", `${d.steps ?? 0} steps, ${d.tool_calls ?? 0} tool calls${whose}${d.detail ? `. ${d.detail}` : ""}`));
      }
      case "model_error":
        return this.row(e, "runtime", d.retrying ? ".bad" : ".bad.problem",
          d.retrying ? `Model error, trying again (attempt ${d.attempt ?? ""})` : `Model error, attempt ${d.attempt ?? ""}`,
          h("div.text", String(d.message || "")));
      case "verification": {
        const passed = d.passed === true;
        // Before the first step a check is meant to fail: the work is what makes it pass.
        const baseline = !passed && d.trigger === "start";
        const what = d.already_passing ? "passes, but did before the work, so it shows nothing" : passed ? "passed" : baseline ? "not passing yet, as expected before the work"
          : d.timed_out ? "failed, timed out" : d.visual ? "failed" : `failed, exit ${d.exit_code}`;
        return this.row(e, "check", d.already_passing ? "" : passed ? ".good" : baseline ? "" : ".bad.problem", `Check #${d.task ?? ""} ${what}`,
          h("div.text", String(d.check || "")), !passed && d.output ? h("pre", String(d.output)) : null);
      }
      case "check_updated":
        return this.row(e, "check", "", `Check #${d.task ?? ""} changed, it was ${d.problem || "wrong"}`,
          h("div.text", String(d.reason || "")),
          h("pre", `- ${d.old?.command ?? ""}\n+ ${d.new?.command ?? ""}`));
      case "checkpoint":
        return this.row(e, "runtime", "", d.task ? `Checkpoint after check #${d.task}` : "Checkpoint at the start",
          d.git_commit ? h("div.text.mono", `git ${String(d.git_commit).slice(0, 10)}`) : null);
      case "memory": {
        // Logged before anything of the job's executors is.
        if (d.action === "delegate_started" && Array.isArray(d.job?.executors)) {
          this.noteJob(d.job.id, d.job.executors.map((x: any) => x?.number), null);
        } else if (d.action === "delegate_ended") {
          // Settled, so one that logged no end of its own has died.
          const job = this.jobs.get(String(d.job));
          if (job) this.endOpenExecutors((n) => job.executors.includes(n));
        }
        // The planner checking in on an executor at the end of its steps, or before the
        // stuck ladder ends it: always shown, since it decides whether the executor goes on.
        if (d.action === "check_in" || d.action === "stuck_check_in") {
          const when = d.action === "check_in" ? "at its step limit" : "because it looked stuck";
          const verdict = d.go_on ? (d.steps ? `goes on, ${d.steps} more steps` : "goes on") : "stopped";
          return this.row(e, "chat", d.go_on ? ".advice" : ".advice.bad.problem", `Planner check-in ${when}: ${verdict}`,
            d.detail ? h("div.text", String(d.detail)) : null,
            d.go_on && d.limit ? h("div.text", `Step limit now ${d.limit}.`) : null);
        }
        if (d.action === "profile") {
          const engine = String(d.engine || "unknown").replace(/_/g, " ");
          const kind = String(d.target_kind || "unknown").replace(/_/g, " ");
          const count = Array.isArray(d.re_tools) ? d.re_tools.length : 0;
          return this.row(e, "memory", "", `Tool profile: ${String(d.mode || "")} \u00b7 ${engine} \u00b7 ${kind} \u00b7 ${count} tools`,
            d.note ? h("div.text", short(String(d.note), 320)) : null);
        }
        const ids = d.record ? `#${d.record}` : (d.records || []).map((r: number) => `#${r}`).join(" ");
        return this.row(e, "memory", "", `Memory: ${String(d.action || "").replace(/_/g, " ")} ${ids}`,
          d.context ? h("div.text", short(String(d.context), 300)) : null);
      }
      case "advice": {
        // An executor asked the planner, itself or from the stuck ladder.
        const asked = d.question ? `“${short(String(d.question), 200)}”` : String(d.why || "");
        if (d.error) {
          return this.row(e, "runtime", ".bad.problem", "The planner could not answer",
            h("div.text", asked), h("div.text", short(String(d.error), 300)));
        }
        const title = d.question ? "Asked the planner"
          : d.purpose === "check_in" ? "The planner checked in at the step limit"
          : d.purpose === "stuck_check_in" ? "The planner checked in before ending it as stuck"
          : "The planner stepped in";
        return this.row(e, "chat", ".advice", title,
          h("div.text.advice-why", asked), h("div.text.advice-answer", String(d.answer || "")));
      }
      case "stuck":
        return this.row(e, "runtime", ".bad.problem", `Stuck, rung ${d.rung_number ?? ""}: ${String(d.rung || "").replace(/_/g, " ")}`,
          h("div.text", [d.description, d.detail].filter(Boolean).join(". ")));
      case "settings":
        return d.error
          ? this.row(e, "runtime", ".bad.problem", `Executor not changed to ${d.executor ?? "?"}`, h("div.text", String(d.error)))
          : this.row(e, "milestone", "", `Executor changed to ${d.model || d.executor || "?"}`,
            h("div.text", "Work handed out from here on runs on it."));
      case "compaction":
        return this.row(e, "runtime", "", `Context reset: ${String(d.reason || "").replace(/_/g, " ")}`,
          h("div.text", `About ${count(d.before_tokens ?? 0)} tokens down to ${count(d.after_tokens ?? 0)}`));
      default:
        return this.row(e, "runtime", "", e.kind.replace(/_/g, " "), h("pre", JSON.stringify(d, null, 2)));
    }
  }

  /** Shows the reply being written as a card after the last step, or removes it. An
   *  executor's reply goes into its own timeline. */
  showDraft(draft: DraftView | null) {
    for (const handoff of this.handoffs.values()) {
      handoff.timeline.showDraft(draft && draft.executor === handoff.number ? draft : null);
    }
    if (draft && draft.executor && !this.nested) draft = null;
    if (!draft || (!draft.thinking && !draft.text && !draft.tools.length)) {
      this.ghost?.remove();
      this.ghost = null;
      return;
    }
    // A finished step's card replaces the draft for it. The planner answering a question
    // writes during the executor's step, so its draft stays.
    if (!draft.consult && this.cards.has(draft.step)) {
      this.ghost?.remove();
      this.ghost = null;
      return;
    }
    const tail = (text: string, n: number) => (text.length > n ? "…" + text.slice(-n) : text);
    const ghost = h("div.step-card.live.cat-step",
      draft.consult
        ? h("div.step-head", h("span.step-num", "The planner"), h("span.step-meta", "answering…"))
        : h("div.step-head", h("span.step-num", `Step ${draft.step}`), h("span.step-meta", "writing…")),
      draft.thinking ? h("div.live-thinking", tail(draft.thinking, 700)) : null,
      draft.text ? h("div.step-text", tail(draft.text, 1500)) : null,
      draft.tools.length ? h("div.calls", draft.tools.map((t, i) => h("div.call-line.pending",
        h("span.call-state", "…"), h("span.call-name", t),
        h("span.call-label", i === draft.tools.length - 1 && draft.tool_input_chars
          ? `writing arguments, ${count(draft.tool_input_chars)} characters` : "")))) : null);
    if (this.ghost) this.ghost.replaceWith(ghost);
    else this.el.append(ghost);
    this.ghost = ghost;
  }

  private addStep(e: RunEvent, d: any) {
    const step = Number(d.step ?? 0);
    this.lastStep = Math.max(this.lastStep, step);
    const calls: any[] = d.tool_calls || [];
    const reasoning = typeof d.reasoning?.text === "string" ? d.reasoning.text.trim() : "";
    const usage = d.usage || {};
    const meta = [
      new Date(e.at_ms).toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" }),
      usage.completion_tokens ? `${count(usage.completion_tokens)} out` : "",
      usage.prompt_tokens ? `${count(usage.prompt_tokens)} in${usage.cached_tokens ? `, ${Math.round((usage.cached_tokens * 100) / usage.prompt_tokens)}% cached` : ""}` : "",
      typeof usage.cost_micros === "number" && usage.cost_micros > 0 ? dollars(usage.cost_micros) : "",
      d.finish_reason && /max_tokens|length/i.test(d.finish_reason) ? "cut off at the reply limit" : "",
    ].filter(Boolean).join(" · ");
    const callsBox = h("div.calls");
    const el = h("div.step-card.cat-step", { "data-step": String(step) },
      h("div.step-head", h("span.step-num", `Step ${step}`), h("span.step-meta", meta)),
      reasoning ? h(`details.reasoning`, { open: this.reasoningOpen },
        h("summary", h("span.r-label", "Thinking"), h("span.r-gist", short(reasoning, 160))),
        h("div.r-text", reasoning)) : null,
      d.text && String(d.text).trim() ? h("div.step-text", String(d.text)) : null,
      callsBox);
    const card: StepCard = { step, el, calls: callsBox, slots: [] };
    this.cards.set(step, card);
    for (const c of calls) {
      const args = parseArgs(c.arguments);
      const state = h("span.call-state");
      const gist = h("span.call-gist");
      const body = h("div.call-body");
      const details = h("details.call",
        h("summary.call-line", state, h("span.call-name", c.name), h("span.call-label", callLabel(c.name, args)), gist),
        body) as HTMLDetailsElement;
      const slot: CallSlot = {
        key: `${step}:${c.id}`, step, name: c.name, args, rawArgs: String(c.arguments ?? ""),
        startedMs: null, endedMs: null, ok: null, result: "", resultChars: 0, resultSeq: 0, full: null, desktop: null, handoffs: [], el: details, state, gist, body, card,
      };
      // A closed call lets go of a whole result it read; a preview stays.
      details.addEventListener("toggle", () => { if (details.open) this.fill(slot); else slot.full = null; });
      card.slots.push(slot);
      this.slots.set(slot.key, slot);
      callsBox.append(details);
      this.paint(slot);
    }
    if (!calls.length && !(d.text && String(d.text).trim())) {
      callsBox.append(h("div.hint", "No words and no tool calls in this reply."));
    }
    // The finished step replaces its draft.
    if (this.ghost) { this.ghost.remove(); this.ghost = null; }
    this.put(el);
  }

  /** An executor's event, unwrapped into the timeline under its `delegate` call. */
  private addExecutor(e: RunEvent, d: any) {
    const number = Number(d.executor ?? 0);
    const inner: RunEvent = { seq: e.seq, at_ms: e.at_ms, kind: String(d.kind || ""), data: d.data || {} };
    let handoff = this.handoffs.get(number);
    if (!handoff) handoff = this.openHandoff(number);
    if (inner.kind === "run_started") {
      handoff.model = String(inner.data.model || "");
      // Opened at a run's newest part, the call that handed this out may be left out.
      if (!handoff.task) handoff.task = String(inner.data.goal || "").split("\n")[0];
    }
    // A finished executor's chat goes away by itself. The line in the planner's chat
    // that started it brings it back.
    if (inner.kind === "run_ended") this.endHandoff(handoff, String(inner.data.end || ""));
    handoff.timeline.loading = this.loading;
    if (this.loading) {
      handoff.timeline.add(inner);
      this.unpainted.add(handoff);
      return;
    }
    const trail = handoff.trail;
    const follow = !trail || trail.scrollHeight - trail.scrollTop - trail.clientHeight < 48;
    handoff.timeline.add(inner);
    this.paintHandoff(handoff);
    if (trail && follow) trail.scrollTop = trail.scrollHeight;
  }

  /** Marks an executor's run ended and puts its chat away. */
  private endHandoff(handoff: Handoff, end: string) {
    handoff.end = end || "ended";
    // Put away, so it keeps only its last rows in the page; the rest are a click away.
    handoff.timeline.shrink(ENDED_ROWS_KEPT);
    handoff.setOpen(false);
    handoff.show(false);
    if (handoff.input) {
      handoff.input.disabled = true;
      handoff.input.placeholder = "This executor has ended. Message the planner instead.";
    }
  }

  private noteJob(id: unknown, executors: unknown[], slot: CallSlot | null) {
    const known = this.jobs.get(String(id));
    this.jobs.set(String(id), { executors: known?.executors ?? executors.map(Number), slot: slot ?? known?.slot ?? null });
  }

  /** The background job an executor works in, if it does. */
  private jobOf(number: number): Job | null {
    for (const job of this.jobs.values()) if (job.executors.includes(number)) return job;
    return null;
  }

  /** Ends the executors `which` picks that are still shown as working, as stopped without
   *  a report. */
  private endOpenExecutors(which: (executor: number) => boolean) {
    for (const handoff of this.handoffs.values()) {
      if (handoff.end || !which(handoff.number)) continue;
      this.endHandoff(handoff, "stopped without a report");
      if (this.loading) this.unpainted.add(handoff);
      else this.paintHandoff(handoff);
    }
  }

  /** Ends `loading`: paints each executor chat that took events meanwhile, once, and
   *  shows its newest. */
  finishLoading() {
    this.loading = false;
    for (const handoff of this.unpainted) {
      this.paintHandoff(handoff);
      if (handoff.trail) handoff.trail.scrollTop = handoff.trail.scrollHeight;
    }
    this.unpainted.clear();
  }

  private openHandoff(number: number): Handoff {
    // The handoff call with room for another executor run: a delegate call with none
    // yet, or a delegate_parallel call with fewer than it has tasks. It is the first such
    // call of the newest step, since several delegate calls in one reply start their
    // executors in the order they were written. One in the background has its own call,
    // which has its result by now, and is not taken for one the planner waits on.
    const job = this.jobOf(number);
    let slot: CallSlot | null = job?.slot ?? null;
    for (const s of this.slots.values()) {
      if (job) break;
      if (s.ok !== null) continue;
      const tasks = Array.isArray(s.args?.tasks) ? s.args.tasks : [];
      const room = (s.name === "delegate" && !s.handoffs.length)
        || (s.name === "delegate_parallel" && s.handoffs.length < tasks.length);
      if (room && (!slot || s.step > slot.step)) slot = s;
    }
    const timeline = new Timeline(true);
    timeline.setReasoningOpen(this.reasoningOpen);
    timeline.setFilter(this.filter);
    const head = h("span.handoff-head");
    let task = "";
    if (slot && slot.name === "delegate_parallel") {
      const index = job ? job.executors.indexOf(number) : slot.handoffs.length;
      task = String(slot.args?.tasks?.[index]?.task ?? "");
    }
    else if (slot) task = String(slot.args?.task ?? "");
    let handoff: Handoff;
    if (this.chats && !this.nested) {
      // A chat of its own, below the planner's.
      const planBox = h("div.plan-box");
      const now = h("div.now-box");
      const trail = h("div.trail.exec-trail", timeline.el);
      // A pane of its own: its head folds and opens it, its plan stays on top, its trail
      // scrolls on its own, and the bar at its bottom sets its height.
      const el = h("div.card.pane.exec-chat.open");
      const setOpen = (open: boolean) => { el.classList.toggle("open", open); };
      const show = (shown: boolean) => { el.classList.toggle("gone", !shown); };
      // Once its executor has ended, its chat can be put away again by hand.
      const close = h("button.exec-close", {
        type: "button", title: "Put this chat away. Its line in the planner's chat brings it back.",
        onclick: () => show(false),
      }, "\u00d7");
      const bar = h("button.exec-head", {
        type: "button", title: "Open or fold this executor's chat",
        onclick: () => setOpen(!el.classList.contains("open")),
      }, head);
      // Stops this executor alone. The planner hears that you stopped it and goes on.
      let stopBtn: HTMLButtonElement | null = null;
      if (this.halt) {
        const halt = this.halt;
        stopBtn = h("button.btn.btn-line.exec-stop", {
          type: "button", hidden: true,
          title: "Stop this executor only. What it changed so far is kept, and the planner goes on without it.",
          onclick: async () => {
            const x = this.handoffs.get(number);
            if (!x || x.stopping || x.end) return;
            x.stopping = true;
            stopBtn!.disabled = true;
            stopBtn!.textContent = "Stopping\u2026";
            try {
              await halt(number);
            } catch {
              x.stopping = false;
              stopBtn!.disabled = false;
              stopBtn!.textContent = "Stop";
            }
          },
        }, "Stop") as HTMLButtonElement;
      }
      // Its own message box: what is typed here goes to this executor alone.
      let input: HTMLTextAreaElement | null = null;
      let composer: HTMLElement | null = null;
      if (this.say) {
        const say = this.say;
        const send = async () => {
          const text = input!.value.trim();
          if (!text || input!.disabled) return;
          input!.disabled = true;
          try {
            await say(number, text);
            input!.value = "";
          } catch {
            // The message stays in the box; the error was shown.
          } finally {
            input!.disabled = !!this.handoffs.get(number)?.end;
          }
        };
        input = h("textarea.say-input", {
          rows: "1", spellcheck: "true",
          placeholder: `Message executor ${number}. It reads this at its next step.`,
          onkeydown: (e: KeyboardEvent) => {
            if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); void send(); }
          },
        }) as HTMLTextAreaElement;
        composer = h("div.composer.exec-composer", input,
          h("button.btn.btn-dark", { type: "button", onclick: () => void send() }, "Send"));
      }
      // Laid out like the planner's chat: head, Now line, plan, steps, message box.
      el.append(bar, ...(stopBtn ? [stopBtn] : []), close, h("div.exec-body", now, planBox, trail, composer), paneGrip(el));
      const link = h("button.handoff-link", {
        type: "button", title: "Show this executor's chat",
        onclick: () => { show(true); setOpen(true); el.scrollIntoView({ behavior: "smooth", block: "nearest" }); },
      });
      handoff = { number, task, model: "", end: null, timeline, el, setOpen, show, head, planBox, planKey: "", trail, link, input, now, stopBtn, stopping: false };
      this.chats.append(el);
      this.chats.classList.add("has-chats");
      if (slot) {
        const last = slot.handoffs[slot.handoffs.length - 1];
        (last?.link ?? slot.el).after(link);
        slot.handoffs.push(handoff);
        if (slot.ok !== null && !job) setOpen(false);
      } else {
        this.put(h("div.cat-step", link));
      }
    } else {
      const el = h("details.handoff", { open: true }, h("summary", head), timeline.el) as HTMLDetailsElement;
      const setOpen = (open: boolean) => { el.open = open; };
      const show = (_shown: boolean) => {};
      handoff = { number, task, model: "", end: null, timeline, el, setOpen, show, head, planBox: null, planKey: "", trail: null, link: null, input: null, now: null, stopBtn: null, stopping: false };
      if (slot) {
        const last = slot.handoffs[slot.handoffs.length - 1];
        (last ? last.el : slot.el).after(el);
        slot.handoffs.push(handoff);
        if (slot.ok !== null && !job) setOpen(false);
      } else {
        this.put(h("div.cat-step", el));
      }
    }
    this.handoffs.set(number, handoff);
    return handoff;
  }

  private paintHandoff(handoff: Handoff) {
    const steps = handoff.timeline.lastStep;
    const state = handoff.end ? endLabel(handoff.end).toLowerCase() : "working";
    const bad = !!handoff.end && handoff.end !== "verified" && handoff.end !== "finished";
    handoff.el.classList.toggle("bad", bad);
    handoff.el.classList.toggle("problem", bad);
    handoff.el.classList.toggle("working", !handoff.end);
    handoff.el.classList.toggle("ended", !!handoff.end);
    if (handoff.end && handoff.stopBtn) handoff.stopBtn.hidden = true;
    const parts = () => [
      h("span.handoff-who", `Executor ${handoff.number}`),
      handoff.task ? h("span.handoff-task", short(handoff.task, 90)) : null,
      handoff.model ? h("span.handoff-model", handoff.model) : null,
      h("span.handoff-state", `${state} · ${steps} step${steps === 1 ? "" : "s"}`)];
    clear(handoff.head, ...parts());
    if (handoff.link) {
      handoff.link.classList.toggle("bad", bad);
      clear(handoff.link, h("span.handoff-arrow", "\u2193"), ...parts());
    }
    if (handoff.planBox) {
      const key = JSON.stringify(handoff.timeline.plan);
      if (key !== handoff.planKey) {
        handoff.planKey = key;
        const box = handoff.planBox;
        const was = box.querySelector("details") as HTMLDetailsElement | null;
        const panel = planPanel(handoff.timeline.plan, "Its plan") as HTMLDetailsElement | null;
        if (panel && was) panel.open = was.open;
        clear(box, panel);
      }
    }
  }

  private slot(step: unknown, id: unknown): CallSlot | null {
    return this.slots.get(`${Number(step ?? 0)}:${String(id ?? "")}`) ?? null;
  }

  private paint(slot: CallSlot) {
    const { state, gist } = slot;
    slot.el.classList.toggle("bad", slot.ok === false);
    slot.el.classList.toggle("pending", slot.ok === null);
    if (slot.ok === null) {
      state.textContent = slot.startedMs === null ? "·" : "…";
      state.title = slot.startedMs === null ? "Waiting to run" : "Running";
      gist.textContent = slot.startedMs === null ? "" : "running";
    } else {
      state.textContent = slot.ok ? "✓" : "✗";
      state.title = slot.ok ? "Worked" : "Failed";
      const took = slot.startedMs !== null && slot.endedMs !== null && slot.endedMs - slot.startedMs >= 1000
        ? `${duration(slot.endedMs - slot.startedMs)} · ` : "";
      const desk = slot.desktop && slot.desktop.screen_changed === false ? "screen unchanged · " : "";
      gist.textContent = took + desk + firstLine(slot.result);
    }
    if (slot.el.open) this.fill(slot);
  }

  /** Builds an opened call's details: what it asked for and what came back. */
  private fill(slot: CallSlot) {
    clear(slot.body,
      h("div.call-sec", "Asked"),
      argsView(slot.name, slot.args, slot.rawArgs),
      slot.desktop?.action ? h("div.hint", short(String(slot.desktop.action), 300)) : null,
      slot.desktop?.reason ? h("div.hint", String(slot.desktop.reason)) : null,
      h("div.call-sec", slot.ok === null ? "No result yet" : slot.ok ? "Result" : "Error"),
      slot.ok === null ? null : h(`pre${slot.ok ? "" : ".bad"}`, this.resultText(slot)));
  }

  /** The result to show in an open call. A preview is shown at once and the whole result
   *  read in the background, then the call filled again if it is still open. */
  private resultText(slot: CallSlot): string {
    if (slot.full !== null) return slot.full || "(empty)";
    if (slot.resultChars <= slot.result.length || !readResult) return slot.result || "(empty)";
    const seq = slot.resultSeq;
    readResult(seq).then((text) => {
      if (text === null || slot.resultSeq !== seq || !slot.el.open) return;
      slot.full = text;
      this.fill(slot);
    }).catch(() => {});
    return `${slot.result}\n… reading the rest (${count(slot.resultChars)} characters)`;
  }

  private row(e: RunEvent, cat: Category, cls: string, kind: string, ...body: any[]) {
    this.put(h(`div.ev.cat-${cat}${cls}`, h("div.seq", String(e.seq)), h("div", h("div.kind", kind), ...body)));
  }

  private put(el: HTMLElement) {
    // The waiting notice is only ever the first row. Looking just there keeps adding a
    // row from searching every row before it, which a long run has thousands of.
    const first = this.el.firstElementChild;
    if (first?.classList.contains("empty")) first.remove();
    if (this.loading) el.classList.add("quiet");
    if (this.ghost) this.el.insertBefore(el, this.ghost);
    else this.el.append(el);
    this.trim();
  }

  /** Keeps at most `rows` rows in the page from here on. */
  shrink(rows: number) {
    this.keep = Math.min(this.keep, rows);
    this.trim();
  }

  /** Takes the oldest rows out of the page while it holds more than `keep`. */
  private trim() {
    let rows = this.el.childElementCount - (this.earlier ? 1 : 0) - (this.ghost ? 1 : 0);
    if (rows <= this.keep) return;
    // Taken out in batches, so the button is not redrawn for every new row.
    const target = this.keep - Math.floor(this.keep / 10);
    while (rows > target) {
      const first = this.earlier ? this.earlier.nextElementSibling : this.el.firstElementChild;
      if (!first || first === this.ghost) break;
      first.remove();
      this.hidden.push(first as HTMLElement);
      rows--;
    }
    const limit = this.nested ? NESTED_HIDDEN_KEPT : HIDDEN_KEPT;
    if (!Timeline.keepAll && this.hidden.length > limit + Math.floor(limit / 10)) {
      this.forget(this.hidden.splice(0, this.hidden.length - limit));
    }
    this.paintEarlier();
  }

  /** Lets go of rows for good, and of what pointed at them. */
  private forget(rows: HTMLElement[]) {
    this.dropped += rows.length;
    const gone = new Set(rows);
    for (const [step, card] of this.cards) {
      if (!gone.has(card.el)) continue;
      this.cards.delete(step);
      for (const slot of card.slots) this.slots.delete(slot.key);
    }
  }

  /** The button at the top that puts the rows taken out back, a batch at a time. */
  private paintEarlier() {
    if (!this.hidden.length && !this.dropped) {
      this.earlier?.remove();
      this.earlier = null;
      return;
    }
    if (!this.earlier) {
      this.earlier = h("button.btn.btn-line.earlier-rows", {
        type: "button",
        onclick: () => {
          if (!this.hidden.length) { Timeline.loadWhole?.(); return; }
          const back = this.hidden.splice(Math.max(0, this.hidden.length - EARLIER_BATCH));
          // Shown on purpose, so they stay until the run is opened again.
          this.keep += back.length;
          this.earlier!.after(...back);
          this.paintEarlier();
        },
      });
      this.el.prepend(this.earlier);
    }
    const n = this.hidden.length;
    const let_go = this.dropped ? ` \u00b7 ${this.dropped.toLocaleString()} older let go to save memory` : "";
    this.earlier.textContent = n
      ? `Show ${Math.min(n, EARLIER_BATCH).toLocaleString()} earlier rows (${n.toLocaleString()} hidden${let_go})`
      : `${this.dropped.toLocaleString()} older rows were let go to save memory. Load the whole run to keep them all`;
  }
}

/** One line on what the run is doing this moment. During a handoff it follows the
 *  executor, marked with its number. */
export function nowLine(opts: {
  running: boolean; stopping: boolean; status: string; detail: string | null;
  pending: Running | null; draft: DraftView | null; lastEventMs: number; step: number;
}): HTMLElement {
  const { running, stopping, status, pending, draft } = opts;
  const since = (ms: number) => duration(Date.now() - ms);
  const who = (executor?: number) => (executor ? h("span.now-exec", `Executor ${executor}`) : null);
  if (!running) {
    return h("div.now.idle", h("span.now-dot"), h("span.now-what", `Not running · ${status.replace(/_/g, " ")}`),
      opts.detail ? h("span.now-detail", short(opts.detail, 160)) : null);
  }
  if (stopping) return h("div.now", h("span.now-dot"), h("span.now-what", "Stopping…"));
  // A handoff with nothing running inside it yet: the executor is thinking or waiting.
  const waitingHandoff = pending && (pending.name === "delegate" || pending.name === "delegate_parallel") && pending.executor !== undefined;
  if (pending && !waitingHandoff) {
    return h("div.now", h("span.now-dot"), who(pending.executor), h("span.now-step", `Step ${pending.step}`),
      h("span.now-what", `Running ${pending.name}`), h("span.now-detail.mono", pending.label),
      h("span.now-time", since(pending.startedMs)));
  }
  if (draft && (draft.thinking || draft.text || draft.tools.length)) {
    const last = (text: string) => short(text.split(/(?<=[.!?\n])\s/).filter((s) => s.trim()).slice(-1)[0] || text, 180);
    const what = draft.tools.length
      ? [`Writing a ${draft.tools[draft.tools.length - 1]} call`, draft.tool_input_chars ? `${count(draft.tool_input_chars)} characters so far` : ""]
      : draft.text ? ["Writing", last(draft.text)] : ["Thinking", last(draft.thinking)];
    if (draft.consult) what[0] = draft.text ? "The planner is answering" : "The planner is thinking";
    return h("div.now", h("span.now-dot"), who(draft.executor), h("span.now-step", `Step ${draft.step}`),
      h("span.now-what", what[0]), what[1] ? h("span.now-detail", what[1]) : null);
  }
  if (pending && waitingHandoff) {
    return h("div.now", h("span.now-dot"), who(pending.executor), h("span.now-step", `Step ${(pending.executorStep ?? 0) + 1}`),
      h("span.now-what", "Waiting for the model"), h("span.now-detail", pending.label),
      h("span.now-time", since(opts.lastEventMs || pending.startedMs)));
  }
  return h("div.now", h("span.now-dot"), h("span.now-step", `Step ${opts.step + 1}`),
    h("span.now-what", "Waiting for the model"), opts.lastEventMs ? h("span.now-time", since(opts.lastEventMs)) : null);
}

/** A bar along the bottom of a chat pane that sets its height when dragged. `key`
 *  keeps the height between visits. */
export function paneGrip(pane: HTMLElement, key?: string): HTMLElement {
  const MIN = 120;
  if (key) {
    const saved = Number(localStorage.getItem(key) || 0);
    if (saved >= MIN) pane.style.height = `${saved}px`;
  }
  const grip = h("div.pane-grip", { title: "Drag to make this chat taller or shorter. Double click for the usual height." });
  grip.addEventListener("pointerdown", (e: PointerEvent) => {
    e.preventDefault();
    const startY = e.clientY;
    const startH = pane.getBoundingClientRect().height;
    grip.setPointerCapture(e.pointerId);
    grip.classList.add("dragging");
    document.body.classList.add("pane-dragging");
    const move = (m: PointerEvent) => {
      pane.style.height = `${Math.max(MIN, Math.round(startH + m.clientY - startY))}px`;
    };
    const up = () => {
      grip.classList.remove("dragging");
      document.body.classList.remove("pane-dragging");
      grip.removeEventListener("pointermove", move);
      grip.removeEventListener("pointerup", up);
      grip.removeEventListener("pointercancel", up);
      if (key) localStorage.setItem(key, String(Math.round(pane.getBoundingClientRect().height)));
    };
    grip.addEventListener("pointermove", move);
    grip.addEventListener("pointerup", up);
    grip.addEventListener("pointercancel", up);
  });
  // A double click goes back to the default height.
  grip.addEventListener("dblclick", () => {
    pane.style.height = "";
    if (key) localStorage.removeItem(key);
  });
  return grip;
}

const PLAN_MARK: Record<string, string> = { pending: "○", running: "…", done: "✓", failed: "✗", skipped: "–" };

/** A plan pinned on top of its chat: the planner's phases, or an executor's own plan. */
export function planPanel(plan: PlanStep[] | null, title = "Plan"): HTMLElement | null {
  if (!plan || !plan.length) return null;
  const done = plan.filter((s) => s.status === "done" || s.status === "skipped").length;
  return h("details.plan", { open: true },
    h("summary.plan-head", h("span.plan-title", title), h("span.plan-count", `${done} of ${plan.length} done`)),
    h("ol.plan-steps", plan.map((s) => h(`li.plan-step.${s.status}`, { title: [s.detail, ...(s.checks || [])].filter(Boolean).join("\n") },
      h("span.plan-mark", PLAN_MARK[s.status] || "○"), h("span.plan-text", s.title)))));
}
