// Renaming a run in the list and on its own page, on the backend of the ?mock=1 preview.
import test from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import { FakeElement } from "../test-dom.ts";

// Polls run when a test says so, and only the last one asked for.
let poll: (() => void) | undefined;
Object.assign(FakeElement.prototype, { scrollTo() {}, removeAttribute() {} });
Object.assign(document, {
  body: new FakeElement("body"), hidden: false, querySelector: () => null, addEventListener() {}, removeEventListener() {},
});
Object.assign(globalThis, {
  window: {
    setTimeout: (fn: () => void, ms: number) => { if (ms === 4000) poll = fn; return 0; },
    clearTimeout() {}, setInterval: () => 0, addEventListener() {}, removeEventListener() {},
  },
  localStorage: { getItem: () => null, setItem() {} },
});

async function load<T>(path: string): Promise<T> {
  const file = fileURLToPath(new URL(path, import.meta.url));
  return (await runnerImport<T>(file, { configFile: false, logLevel: "error" })).module;
}
await load("../mock-tauri.ts");
const { runsView } = await load<typeof import("./runs.ts")>("./runs.ts");
const { runView } = await load<typeof import("./run.ts")>("./run.ts");

const backend = (window as any).__TAURI_INTERNALS__;
const preview = backend.invoke;
let answers: Record<string, (args: any) => unknown> = {};
let renames: any[] = [];
// Each answer is a copy, as it is from the real backend.
backend.invoke = async (command: string, args: any) => {
  if (command === "rename_run") renames.push(args);
  const answer = await (answers[command] ? answers[command](args) : preview(command, args));
  return answer === undefined ? undefined : structuredClone(answer);
};
const settled = async () => { for (let i = 0; i < 6; i++) await new Promise((done) => setImmediate(done)); };

let sides = 0;
let opened: any[] = [];
async function open(view: (app: any) => HTMLElement) {
  renames = []; sides = 0; opened = []; poll = undefined;
  const app = { overview: {}, go: (route: any) => opened.push(route), refreshSide() { sides += 1; }, onLeave() {}, beforeLeave() {} };
  const page = view(app) as unknown as FakeElement;
  await settled();
  return page;
}
const pencil = (page: FakeElement, n = 0) => page.all("rename-btn")[n].fire("click");
const input = (page: FakeElement) => page.all("rename-box")[0]?.querySelector("input");
async function answer(page: FakeElement, value: string, key: string) {
  input(page)!.value = value;
  input(page)!.fire("keydown", { key });
  await settled();
}
const names = (page: FakeElement) => page.all("run-name").map((n) => n.children[0].textContent);
const [GOAL, OTHER] = ["Create a player cheat menu", "Map the player structure"];
const reset = async () => {
  answers = {};
  for (const id of ["demo-run", "demo-spent"]) await preview("rename_run", { id, title: "" });
};

test("Enter names one run in the list, and an empty name gives the goal back", async () => {
  await reset();
  const page = await open(runsView);
  assert.deepEqual(names(page), [GOAL, OTHER]);
  pencil(page, 1);
  assert.equal(input(page)!.value, "");
  await answer(page, "  Меню 🎯  ", "Enter");
  assert.deepEqual(renames, [{ id: "demo-spent", title: "Меню 🎯" }]);
  assert.deepEqual(names(page), [GOAL, "Меню 🎯"]);
  assert.equal(sides, 1, "the sidebar is asked to follow");
  assert.deepEqual(opened, [], "the row was not opened");
  assert.deepEqual(names(await open(runsView)), [GOAL, "Меню 🎯"]);

  const again = await open(runsView);
  pencil(again, 1);
  assert.equal(input(again)!.value, "Меню 🎯");
  await answer(again, "   ", "Enter");
  assert.deepEqual(names(again), [GOAL, OTHER]);
});

test("Escape, or Enter without a change, leaves the name alone", async () => {
  await reset();
  const page = await open(runsView);
  for (const [value, key] of [["Something else", "Escape"], ["  ", "Enter"]]) {
    pencil(page);
    await answer(page, value, key);
    assert.equal(input(page), undefined);
    assert.deepEqual(names(page), [GOAL, OTHER]);
  }
  // Enter that only ends the composing of a character is not an answer.
  pencil(page);
  input(page)!.value = "メニ";
  input(page)!.fire("keydown", { key: "Enter", isComposing: true });
  await settled();
  assert.ok(input(page));
  assert.deepEqual(renames, []);
});

test("a long name comes back as the backend kept it", async () => {
  await reset();
  const page = await open(runsView);
  pencil(page);
  await answer(page, "x".repeat(300), "Enter");
  assert.equal(names(page)[0], "x".repeat(120));
});

test("a name that could not be saved stays in the box", async () => {
  await reset();
  answers.rename_run = () => { throw "The disk is full."; };
  const page = await open(runsView);
  pencil(page);
  await answer(page, "Aim menu", "Enter");
  assert.equal(input(page)!.value, "Aim menu");
  assert.equal(input(page)!.disabled, false);
  assert.equal(sides, 0);
});

test("the list keeps the box while runs go on, and an old list does not undo a name", async () => {
  await reset();
  const page = await open(runsView);
  pencil(page);
  const box = input(page)!;
  box.value = "Aim";
  const list = structuredClone(await preview("list_runs"));
  list[0].steps = 9;
  answers.list_runs = () => list;
  poll!();
  await settled();
  assert.equal(input(page), box, "a new list did not take the box away");

  let send = (_: any) => {};
  answers.list_runs = () => new Promise((done) => { send = done; });
  poll!();
  await settled();
  await answer(page, "Aim menu", "Enter");
  send(list.map((r: any) => ({ ...r, steps: 10 })));
  await settled();
  assert.deepEqual(names(page), ["Aim menu", OTHER]);
});

for (const live of [true, false]) {
  test(`a ${live ? "running" : "stopped"} run is named on its page, with its goal kept under the name`, async () => {
    await reset();
    const detail = structuredClone(await preview("run_detail", { id: "demo-run" }));
    Object.assign(detail.summary, live ? { live: true, status: "running" } : { status: "stopped" });
    answers.run_detail = () => detail;
    const page = await open((app) => runView(app, "demo-run"));
    const meta = page.all("meta")[0].textContent;
    assert.equal(page.querySelector("h1")!.textContent, GOAL);
    pencil(page);
    await answer(page, "Dropped", "Escape");
    assert.equal(page.querySelector("h1")!.textContent, GOAL);
    pencil(page);
    await answer(page, "Aim menu", "Enter");
    assert.deepEqual(renames, [{ id: "demo-run", title: "Aim menu" }]);
    assert.equal(page.querySelector("h1")!.textContent, "Aim menu");
    assert.equal(page.all("run-goal-full")[0].textContent, GOAL);
    assert.equal(page.all("meta")[0].textContent, meta);
    assert.equal(sides, 1);
    pencil(page);
    await answer(page, "", "Enter");
    assert.equal(page.querySelector("h1")!.textContent, GOAL);
    assert.equal(page.all("run-goal-full").length, 0);
  });
}
