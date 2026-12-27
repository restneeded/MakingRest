// How a run stands, in words and numbers: why it ended, what it has used, and what it needs
// to go on. No page here, so it can be tested on its own.
import { duration } from "./dom.ts";

/** What the whole run did, executors included, over all its sessions. */
export interface RunMetrics {
  /** Steps used, which the step limit is measured against. */
  steps: number;
  model_calls: number; delegated_model_calls: number;
  tool_calls: number; delegated_tool_calls: number;
  compactions: number; delegated_runs: number; sessions: number;
  /** Time spent working, without the gaps between sessions. */
  active_ms: number;
}

interface Standing { status: string; end?: string | null; live?: boolean; }
interface Limits { max_steps: number | null; max_wall_secs?: number | null; metrics?: RunMetrics; }

const ENDS: Record<string, string> = {
  verified: "Verified",
  finished: "Finished",
  needs_review: "Needs review",
  step_budget: "Step limit reached",
  wall_clock: "Time limit reached",
  stopped: "Stopped",
  stuck: "Stuck",
  model_stopped: "Model stopped early",
  model_failed: "Model error",
  context_exhausted: "Context full",
};

/** An end reason from the log in plain words, as the command line names it. */
export function endLabel(end: string): string {
  if (ENDS[end]) return ENDS[end];
  const text = (end || "ended").replace(/_/g, " ");
  return text[0].toUpperCase() + text.slice(1);
}

/** Where the run stands. The stored status calls every end that can be resumed stopped, so
 *  the end reason says which it was. A status the person or a later check set wins. */
export function runLabel(s: Standing): string {
  if (s.live || s.status === "running") return "Running";
  return endLabel((s.status === "stopped" || s.status === "failed") && s.end ? s.end : s.status);
}

/** The limits a run has used up. Both count the whole run, so it cannot go on under them. */
export function spentLimits(s: Limits): { steps: boolean; time: boolean } {
  const m = s.metrics;
  return {
    steps: !!m && s.max_steps !== null && m.steps >= s.max_steps,
    time: !!m && !!s.max_wall_secs && m.active_ms >= s.max_wall_secs * 1000,
  };
}

/** Seconds in a time as the command line takes it (90s, 15m, 2h, or plain seconds), or null. */
export function parseTime(text: string): number | null {
  const m = /^(\d+)([smh]?)$/.exec(text.trim());
  return m ? Number(m[1]) * ({ "": 1, s: 1, m: 60, h: 3600 } as Record<string, number>)[m[2]] : null;
}

export interface Budget { maxSteps?: number; maxTime?: string; }

/** What a resume changes. Whatever is left out stays as the run has it. */
export interface ResumeChanges extends Budget {
  /** Another game folder, or empty text to go on without one. */
  gameDir?: string;
  /** Another folder to work in. */
  workdir?: string;
}

/** The game folder to resume with, or undefined when it is the one the run has. */
export function changedGameDir(stored: string | null | undefined, text: string): string | undefined {
  const dir = text.trim();
  return dir === (stored ?? "").trim() ? undefined : dir;
}

/** The work folder to resume in, or undefined when the box is empty or names the one the run
 *  has: a run always works somewhere. */
export function changedWorkdir(stored: string | null | undefined, text: string): string | undefined {
  return changedGameDir(stored, text) || undefined;
}

/** The limits to resume with, from what the person typed. An empty box keeps the stored
 *  limit, except that a spent one needs a larger number: it is never raised for them. */
export function resumeBudget(s: Limits, stepsText: string, timeText: string): { budget: Budget } | { error: string; field: "steps" | "time" } {
  const spent = spentLimits(s);
  const used = s.metrics?.steps ?? 0;
  const budget: Budget = {};
  const steps = stepsText.trim();
  if (steps) {
    if (!/^\d+$/.test(steps) || Number(steps) < 1) {
      return { field: "steps", error: "The step limit must be a whole number of at least 1" };
    }
    if (Number(steps) <= used) {
      return { field: "steps", error: `The step limit counts the whole run, which has used ${used} steps. Set more than ${used}` };
    }
    budget.maxSteps = Number(steps);
  } else if (spent.steps) {
    return { field: "steps", error: `This run used its ${used} steps. Set a new step limit above ${used} to continue it` };
  }
  const time = timeText.trim();
  const active = s.metrics?.active_ms ?? 0;
  if (time) {
    const secs = parseTime(time);
    if (!secs) return { field: "time", error: "Write the time limit like 90s, 45m, or 2h" };
    if (secs * 1000 <= active) {
      return { field: "time", error: `The time limit counts the whole run, which has worked for ${duration(active)}. Set more than that` };
    }
    budget.maxTime = time;
  } else if (spent.time) {
    return { field: "time", error: `This run used its time limit, ${duration(active)}. Set a longer one to continue it` };
  }
  return { budget };
}

/** Longest name of a run, in characters. The backend cuts what is longer. */
export const TITLE_MAX = 120;

/** What a run is called wherever it is listed: its name, or its goal until it has one. */
export function runTitle(r: { title?: string | null; goal: string }): string {
  return r.title || r.goal || "Untitled run";
}

/** A count over the whole run, naming the executors' part when they had one. */
function withExecutors(all: number, delegated: number, unit = ""): string {
  return all.toLocaleString("en-US") + unit + (delegated ? ` (${delegated.toLocaleString("en-US")} by executors)` : "");
}

/** The run's tool calls for its top bar: the planner's and its executors' together. */
export function toolCallTotal(m: RunMetrics): string {
  return withExecutors(m.tool_calls, m.delegated_tool_calls, " tool calls");
}

/** The rows of the Usage tab that count what the run did. */
export function metricRows(m: RunMetrics | undefined): [string, string][] {
  if (!m) return [];
  const rows: [string, string][] = [
    ["Model calls", withExecutors(m.model_calls, m.delegated_model_calls)],
    ["Tool calls", withExecutors(m.tool_calls, m.delegated_tool_calls)],
    ["Compactions", String(m.compactions)],
  ];
  if (m.delegated_runs) rows.push(["Executor runs", String(m.delegated_runs)]);
  if (m.sessions > 1) rows.push(["Sessions", String(m.sessions)]);
  rows.push(["Active time", duration(m.active_ms)]);
  return rows;
}
