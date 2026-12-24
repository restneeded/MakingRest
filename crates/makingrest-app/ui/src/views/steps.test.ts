// Replays a run's events through the step view, as the run page does.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import { FakeElement } from "../test-dom.ts";

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));
// Built by vite, as in the app: node alone takes neither its syntax nor its imports.
const { module } = await runnerImport<typeof import("./steps.ts")>(here("./steps.ts"), { configFile: false, logLevel: "error" });
const { Timeline } = module;

interface Ev { seq: number; at_ms: number; kind: string; data: any }
/** A planner with two background jobs, executors 1 and 2 in one and 3 in the other, and
 *  executor 4 in the foreground. The app's backend is tested on the same run. */
const run: { events: Ev[]; opened: { why: string; before: number; logged: number; context: number[] }[] } =
  JSON.parse(readFileSync(here("../fixtures/background-run.json"), "utf8"));

function view() {
  const chats = new FakeElement("div");
  const steps = new Timeline(false, chats as any, async () => {}, async () => {});
  /** The numbers of the executors the person can stop and message, whose chat is open. */
  const reachable = () => {
    steps.paintNows(true, false, null);
    return chats.children.filter((chat) => {
      const [stop, input] = [chat.all("exec-stop")[0], chat.all("say-input")[0]];
      const open = chat.classList.contains("open") && !chat.classList.contains("gone");
      assert.equal(!stop.hidden, open, "Stop shows on an open chat only");
      assert.equal(!input.disabled, open, "the message box works in an open chat only");
      return open;
    }).map((chat) => Number(/^Executor (\d+)/.exec(chat.all("handoff-who")[0].textContent)![1]));
  };
  const ends = () => Object.fromEntries(steps.executors().map((x) => [x.number, x.end]));
  return { steps, chats, reachable, ends };
}

const at = (find: (e: Ev) => boolean) => run.events.find(find)!.seq;
const starts = (n: number) => at((e) => e.data.executor === n && e.data.kind === "run_started");
const ends = (n: number) => at((e) => e.data.executor === n && e.data.kind === "run_ended");
const jobEnds = (id: string) => at((e) => e.data.action === "delegate_ended" && e.data.job === id);

test("background executors stay at work until they end, whatever the planner does", () => {
  const { steps, reachable, ends: shown } = view();
  // Executor 3 dies without a word, which the end of its job shows.
  const last: Record<number, number> = { 1: ends(1), 2: ends(2), 3: jobEnds("job-3"), 4: ends(4) };
  for (const e of run.events) {
    steps.add(e);
    const working = [1, 2, 3, 4].filter((n) => starts(n) <= e.seq && e.seq < last[n]);
    assert.deepEqual(steps.working(), working, `after event ${e.seq}, ${e.kind}`);
    assert.deepEqual(reachable(), working, `after event ${e.seq}, ${e.kind}`);
  }
  assert.deepEqual(shown(), { 1: "stopped", 2: "verified", 3: "stopped without a report", 4: "verified" });
});

test("each executor is shown with its own task, under the call that handed it out", () => {
  const { steps } = view();
  for (const e of run.events) steps.add(e);
  assert.deepEqual(steps.executors().map((x) => [x.number, x.task]), [
    [1, "Run the long test."], [2, "Write b."], [3, "Find the crash."], [4, "Write the notes."],
  ]);
  const cards = (steps.el as any as FakeElement).all("step-card");
  const linked = cards.map((card) => card.all("handoff-link").map((l) => l.all("handoff-who")[0].textContent));
  assert.deepEqual(linked.slice(0, 4), [["Executor 1", "Executor 2"], ["Executor 3"], ["Executor 4"], []]);
});

test("the planner waits for its foreground executor and not for those in the background", () => {
  const { steps } = view();
  for (const e of run.events.slice(0, ends(4))) steps.add(e);
  assert.deepEqual(steps.working(), [1, 2, 3, 4]);
  assert.deepEqual(steps.waitedFor(), [4]);
  assert.equal(steps.running()?.executor, 4);
});

test("a run opened partway shows the executors still at work", () => {
  for (const { why, before, logged, context } of run.opened) {
    const whole = view();
    for (const e of run.events.slice(0, logged)) whole.steps.add(e);
    const part = view();
    part.steps.loading = true;
    for (const seq of context) part.steps.add(run.events[seq]);
    for (const e of run.events.slice(before, logged)) part.steps.add(e);
    part.steps.finishLoading();
    assert.deepEqual(part.steps.working(), whole.steps.working(), why);
    assert.deepEqual(part.reachable(), whole.reachable(), why);
    for (const x of part.steps.executors()) {
      assert.equal(x.task, whole.steps.executors().find((w) => w.number === x.number)!.task, why);
    }
  }
});

test("the end of the run ends its background executors", () => {
  const { steps, reachable } = view();
  for (const e of run.events.slice(0, ends(2))) steps.add(e);
  assert.deepEqual(steps.working(), [1, 2, 3]);
  steps.add({ seq: 900, at_ms: 900, kind: "run_ended", data: { end: "stopped" } });
  assert.deepEqual(steps.working(), []);
  assert.deepEqual(reachable(), []);
});

test("a foreground executor that died is ended by the planner's next step or a resume", () => {
  for (const next of ["model_message", "run_resumed"]) {
    const { steps, ends: shown } = view();
    // Cut off before executor 4 reports, so it never logs its end.
    for (const e of run.events.slice(0, ends(4))) steps.add(e);
    steps.add({ seq: 900, at_ms: 900, kind: next, data: { step: 4 } });
    assert.deepEqual(shown(), { 1: null, 2: null, 3: null, 4: "stopped without a report" }, next);
  }
});

test("the end of a run says whose tool calls it counts, once it has executors", () => {
  const { steps, chats } = view();
  for (const e of run.events) steps.add(e);
  const last = (el: any) => (el as FakeElement).all("ev").at(-1)!.textContent;
  assert.match(last(steps.el), /7 steps, 7 tool calls by the planner$/);
  // An executor's own end counts its own calls.
  assert.match(last(chats), /1 tool calls$/);

  const alone = view().steps;
  alone.add({ seq: 0, at_ms: 0, kind: "run_ended", data: { end: "verified", steps: 2, tool_calls: 1 } });
  assert.match(last(alone.el), /2 steps, 1 tool calls$/);
});

test("starting over forgets the jobs of before", () => {
  const { steps } = view();
  for (const e of run.events.slice(0, ends(4))) steps.add(e);
  steps.reset();
  assert.deepEqual(steps.executors(), []);
  steps.add(run.events[starts(1)]);
  assert.deepEqual(steps.waitedFor(), [1]);
});
