import test from "node:test";
import assert from "node:assert/strict";
import { changedGameDir, changedWorkdir, endLabel, metricRows, parseTime, resumeBudget, runLabel, runTitle, spentLimits, toolCallTotal, type RunMetrics } from "./run-state.ts";

const metrics = (over: Partial<RunMetrics> = {}): RunMetrics => ({
  steps: 50, model_calls: 50, delegated_model_calls: 0, tool_calls: 61, delegated_tool_calls: 0,
  compactions: 0, delegated_runs: 0, sessions: 1, active_ms: 60_000, ...over,
});

test("a run is called by its name, or by its goal until it has one", () => {
  assert.equal(runTitle({ title: "Aim menu", goal: "Make a menu" }), "Aim menu");
  for (const title of [undefined, null, ""]) assert.equal(runTitle({ title, goal: "Make a menu" }), "Make a menu");
  assert.equal(runTitle({ goal: "" }), "Untitled run");
});

test("every end reason has a plain label, and an unknown one is still shown", () => {
  const labels = {
    verified: "Verified", finished: "Finished", needs_review: "Needs review",
    step_budget: "Step limit reached", wall_clock: "Time limit reached", stopped: "Stopped", stuck: "Stuck",
    model_stopped: "Model stopped early", model_failed: "Model error", context_exhausted: "Context full",
    something_new: "Something new", "not ended": "Not ended",
  };
  for (const [end, label] of Object.entries(labels)) assert.equal(endLabel(end), label);
});

test("the end reason refines a stopped run, and nothing else", () => {
  assert.equal(runLabel({ status: "stopped", end: "step_budget" }), "Step limit reached");
  assert.equal(runLabel({ status: "failed", end: "model_failed" }), "Model error");
  assert.equal(runLabel({ status: "stopped", end: null }), "Stopped");
  // Accepted by the person after it ended for review.
  assert.equal(runLabel({ status: "finished", end: "needs_review" }), "Finished");
  assert.equal(runLabel({ status: "interrupted", end: null }), "Interrupted");
  assert.equal(runLabel({ status: "stopped", end: "step_budget", live: true }), "Running");
});

test("a resume changes the game folder only when the box says something else", () => {
  assert.equal(changedGameDir("D:\\Games\\Demo", " D:\\Games\\Demo "), undefined);
  assert.equal(changedGameDir(null, "  "), undefined);
  assert.equal(changedGameDir(null, "D:\\Games\\Demo"), "D:\\Games\\Demo");
  assert.equal(changedGameDir("D:\\Games\\Demo", ""), "");
});

test("a resume changes the work folder only when the box names another one", () => {
  assert.equal(changedWorkdir("C:\\Projects\\Demo", " C:\\Projects\\Demo "), undefined);
  assert.equal(changedWorkdir("C:\\Projects\\Demo", "  "), undefined);
  assert.equal(changedWorkdir("C:\\Projects\\Demo", " D:\\Demo "), "D:\\Demo");
});

test("a run out of steps needs a new limit above what it used", () => {
  const s = { max_steps: 50, max_wall_secs: 1800, metrics: metrics() };
  assert.deepEqual(spentLimits(s), { steps: true, time: false });
  const empty = resumeBudget(s, "", "");
  assert.ok("error" in empty && empty.field === "steps" && empty.error.includes("above 50"));
  // The limit counts the whole run, so the old number is no new budget.
  assert.ok("error" in resumeBudget(s, "50", ""));
  assert.deepEqual(resumeBudget(s, "80", ""), { budget: { maxSteps: 80 } });
});

test("a run with steps left keeps its limits unless the person changes them", () => {
  const s = { max_steps: 50, max_wall_secs: 1800, metrics: metrics({ steps: 12 }) };
  assert.deepEqual(spentLimits(s), { steps: false, time: false });
  assert.deepEqual(resumeBudget(s, "", ""), { budget: {} });
  assert.deepEqual(resumeBudget(s, "30", "2h"), { budget: { maxSteps: 30, maxTime: "2h" } });
  for (const bad of ["0", "-3", "ten", "1.5"]) assert.ok("error" in resumeBudget(s, bad, ""), bad);
});

test("a run out of time needs a longer limit, and more steps do not stand in for it", () => {
  const s = { max_steps: 100, max_wall_secs: 60, metrics: metrics() };
  assert.deepEqual(spentLimits(s), { steps: false, time: true });
  const steps = resumeBudget(s, "200", "");
  assert.ok("error" in steps && steps.field === "time");
  assert.ok("error" in resumeBudget(s, "", "60s"));
  assert.deepEqual(resumeBudget(s, "", "2m"), { budget: { maxTime: "2m" } });
  assert.equal(parseTime("90"), 90);
  assert.equal(parseTime("soon"), null);
});

test("the tool calls of the whole run name the executors' part, when there is one", () => {
  assert.equal(toolCallTotal(metrics()), "61 tool calls");
  assert.equal(toolCallTotal(metrics({ tool_calls: 10, delegated_tool_calls: 4 })), "10 tool calls (4 by executors)");
});

test("the metrics show calls, compactions, executor runs, sessions, and active time", () => {
  assert.deepEqual(metricRows(metrics()), [
    ["Model calls", "50"], ["Tool calls", "61"], ["Compactions", "0"], ["Active time", "1m 0s"],
  ]);
  assert.deepEqual(metricRows(metrics({
    model_calls: 1200, delegated_model_calls: 900, tool_calls: 3000, delegated_tool_calls: 2800,
    compactions: 4, delegated_runs: 7, sessions: 2, active_ms: 3_725_000,
  })), [
    ["Model calls", "1,200 (900 by executors)"], ["Tool calls", "3,000 (2,800 by executors)"],
    ["Compactions", "4"], ["Executor runs", "7"], ["Sessions", "2"], ["Active time", "1h 2m"],
  ]);
  assert.deepEqual(metricRows(undefined), []);
});
