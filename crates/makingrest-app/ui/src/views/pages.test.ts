// The Runs, Memory, New run, and Settings pages on the backend of the ?mock=1 preview.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import { FakeElement } from "../test-dom.ts";

const kept = () => {
  const values: Record<string, string> = {};
  return {
    values, getItem: (key: string) => values[key] ?? null,
    setItem: (key: string, value: string) => { values[key] = value; }, removeItem: (key: string) => { delete values[key]; },
  };
};
const local = kept();
local.values.draft2 = JSON.stringify({ runtimeDriver: "ironshield" });
const session = kept();
/** What a page waits to do later. A test runs it when it wants to. */
let timers: (() => void)[] = [];
let confirmed = true;
let questions: string[] = [];
Object.assign(FakeElement.prototype, { scrollTo() {}, removeAttribute() {} });
Object.assign(document, {
  body: new FakeElement("body"), documentElement: new FakeElement("html"), hidden: false,
  querySelector: () => null, addEventListener() {}, removeEventListener() {},
});
Object.assign(globalThis, {
  window: {
    setTimeout: (fn: () => void) => timers.push(fn), clearTimeout() {}, setInterval: () => 0,
    addEventListener() {}, removeEventListener() {},
    confirm: (text: string) => { questions.push(text); return confirmed; },
  },
  localStorage: local, sessionStorage: session,
});

async function load<T>(path: string): Promise<T> {
  const file = fileURLToPath(new URL(path, import.meta.url));
  return (await runnerImport<T>(file, { configFile: false, logLevel: "error" })).module;
}
await load("../mock-tauri.ts");
const { runsView } = await load<typeof import("./runs.ts")>("./runs.ts");
const { memoryView } = await load<typeof import("./memory.ts")>("./memory.ts");
const { newRunView } = await load<typeof import("./new-run.ts")>("./new-run.ts");
const { openOnboarding } = await load<typeof import("./onboarding.ts")>("./onboarding.ts");
const { settingsView } = await load<typeof import("./settings.ts")>("./settings.ts");

const backend = (window as any).__TAURI_INTERNALS__;
const preview = backend.invoke;
let calls: { command: string; args: any }[] = [];
let answers: Record<string, (args: any) => unknown> = {};
backend.invoke = async (command: string, args: any) => {
  calls.push({ command, args });
  // Settings changes what it is given, so each answer is a copy.
  return structuredClone(await (answers[command] ? answers[command](args) : preview(command, args)));
};
const asked = (command: string) => calls.filter((c) => c.command === command).map((c) => c.args);
const settled = async () => { for (let i = 0; i < 10; i++) await new Promise((done) => setImmediate(done)); };
/** An answer the test gives when it is ready. */
function later<T>() {
  let give!: (value: T) => void;
  const promise = new Promise<T>((done) => { give = done; });
  return { promise, give: async (value: T) => { give(value); await settled(); } };
}

async function open(view: (app: any) => HTMLElement) {
  calls = [];
  timers = [];
  questions = [];
  confirmed = true;
  const went: any[] = [];
  let guard = () => true;
  const page = view({
    overview: { desktop_dir: "C:\\Desktop", cli: "makingrest.exe" }, go: (route: any) => went.push(route),
    refreshSide() {}, showOnboarding() {}, onLeave() {}, beforeLeave: (fn: () => boolean) => { guard = fn; },
  }) as unknown as FakeElement;
  await settled();
  const text = (cls: string) => page.all(cls).map((e) => e.textContent).join("|");
  const button = (label: string) => {
    const found = page.querySelectorAll("button").find((b) => b.textContent === label);
    assert.ok(found, `no button "${label}"`);
    return found;
  };
  return {
    page, text, went, mayLeave: () => guard(),
    press: async (label: string) => { button(label).fire("click"); await settled(); },
    tab: async (label: string) => {
      page.all("tabs")[0].children.find((b) => b.textContent.startsWith(label))!.fire("click");
      await settled();
    },
    tabs: () => page.all("tabs")[0].children.map((b) => b.textContent),
  };
}

const runs = await preview("list_runs");
const fail = (message: string) => () => { throw message; };

// ----- runs -----

test("the run list comes back after a failed refresh, though no run changed", async () => {
  answers = {};
  const v = await open(runsView);
  const list = v.text("goal-cell");
  assert.match(list, /Create a player cheat menu/);
  const refresh = async () => { timers.pop()!(); await settled(); };

  answers.list_runs = fail("the state folder is locked");
  await refresh();
  assert.equal(v.text("err"), "the state folder is locked");
  answers = {};
  await refresh();
  assert.equal(v.text("err"), "");
  assert.equal(v.text("goal-cell"), list);
});

test("a refresh without changes leaves the run list as it is", async () => {
  answers = {};
  const v = await open(runsView);
  const row = v.page.all("click")[0];
  timers.pop()!();
  await settled();
  assert.equal(v.page.all("click")[0], row);
  answers.list_runs = () => [{ ...runs[0], steps: 99 }];
  timers.pop()!();
  await settled();
  assert.equal(v.page.all("click").length, 1);
  assert.match(v.page.all("click")[0].textContent, /99/);
});

// ----- memory -----

const summary = (id: string, name: string) => ({
  id, name, exe_name: `${id}.exe`, engine: null, anti_cheat: null, preferred_mode: null, current_hash: null,
  facts: 0, open_crashes: 0, stale_facts: 0, targets: 1, stale: false,
});
const games = [summary("g1", "First"), summary("g2", "Second")];
const detail = (id: string) => ({
  profile: { ...games.find((g) => g.id === id)!, notes: null }, targets: [], facts: [], crashes: [],
  recipe: { build: null, launch: null, verify: null, menu: null }, records: [], stale_facts: 0, stale_targets: 0,
  brief: { text: "", tokens: 0, limit: 500, facts_included: 0, facts_omitted: 0, crashes_included: 0, records_included: 0, stale_included: 0, target_hash: null },
});
const gameMemory = () => ({
  memory_games: () => games, memory_game: ({ id }: { id: string }) => detail(id),
}) as Record<string, (args: any) => unknown>;

test("memory that cannot be read says why, until it can be", async () => {
  answers = { memory_games: fail("memory.db is locked") };
  const v = await open(memoryView);
  assert.equal(v.text("err"), "Could not read the games: memory.db is locked");
  answers = {};
  await v.press("Clean");
  assert.equal(v.text("err"), "");
});

test("the memory tabs have no counts until their lists have loaded", async () => {
  const list = later<unknown[]>();
  answers = { ...gameMemory(), list_runs: () => list.promise };
  const v = await open(memoryView);
  assert.deepEqual(v.tabs(), ["Games2", "Notes", "Runs"]);
  assert.match(v.page.textContent, /Loading runs/, "the open game does not wait for the runs");

  await list.give([{ ...runs[0], game_id: "g1" }, runs[1]]);
  assert.deepEqual(v.tabs(), ["Games2", "Notes", "Runs2"]);
  assert.equal(v.page.all("mem-run-row").length, 1, "the game's own run is listed once the runs are there");

  answers.list_runs = fail("no access");
  await v.tab("Runs");
  assert.equal(v.tabs()[2], "Runs");
  assert.equal(v.text("err"), "no access");
});

/** What a run saved: one fact of a game. */
const savedIn = (game_id: string) => ({
  phases: [], total_tokens: 0, shown: [], candidates: [], game_id, game: null, target_hash: null, mode: null,
  game_brief: null, brief_preview: null, target_facts: [fact({ game_id })], target_crashes: [], written: [],
});
const fact = (over: object) => ({
  source: "re", id: 7, source_id: "re:7", game_id: "g1", target_hash: "c1".repeat(32), kind: "offset",
  key: "player.health", value: "+0x10", status: "observed", confidence: null, evidence: "ev_1", run_id: null, tool: null,
  updated_at: 0, stale: false, stale_reason: null, outranked: false, conflict: false, is_current: true, ...over,
});

test("a game opened from a run is shown, though it was the open game already", async () => {
  answers = { ...gameMemory(), memory_run: () => savedIn("g1") };
  const v = await open(memoryView);
  await v.tab("Runs");
  assert.equal(v.page.all("game-detail").length, 0);
  await v.press("Open game");
  assert.equal(v.page.all("game-head").length, 1);
  assert.equal(v.page.all("tabs")[0].all("on")[0].textContent, "Games2");
});

test("a game that loads late does not replace the one opened since", async () => {
  const first = later<unknown>();
  answers = {
    ...gameMemory(), memory_game: ({ id }) => (id === "g1" ? first.promise : detail(id)),
    memory_run: () => savedIn("g2"),
  };
  const v = await open(memoryView);
  await v.tab("Runs");
  await v.press("Open game");
  assert.match(v.text("game-head"), /Second/);
  await first.give(detail("g1"));
  assert.match(v.text("game-head"), /Second/);
});

test("facts show their standing and wait for nobody", async () => {
  const facts = [
    fact({}), fact({ id: 8, key: "player.armor", conflict: true }),
    fact({ id: 9, key: "player.ammo", stale: true, stale_reason: "replaced build" }),
  ];
  answers = { ...gameMemory(), memory_game: ({ id }) => ({ ...detail(id), facts }), memory_fact_update: () => "Marked fact stale." };
  const v = await open(memoryView);
  assert.equal(v.text("fact-status"), "observed|observed \u00b7 conflict");
  const version = v.page.all("fact-toolbar")[0].querySelectorAll("select")[1];
  version.value = "all";
  version.fire("change");
  assert.match(v.text("fact-status"), /observed \u00b7 old version/);

  const labels = v.page.querySelectorAll("button").map((b) => b.textContent);
  assert.ok(!labels.some((label) => /\b(confirm|review)/i.test(label)), labels.join(", "));
  assert.deepEqual(calls.filter((c) => /review|overview|proposal|assign/.test(c.command)), []);
  await v.press("Stale");
  assert.deepEqual(asked("memory_fact_update"), [{ source: "re", id: 7, op: "stale" }]);
});

test("a tab that loads late does not replace the one opened since", async () => {
  answers = gameMemory();
  const v = await open(memoryView);
  const list = later<unknown[]>();
  answers.list_runs = () => list.promise;
  await v.tab("Runs");
  await v.tab("Games");
  await list.give(runs);
  assert.equal(v.page.all("game-head").length, 1);
  assert.equal(v.page.all("run-list").length, 0);
});

// ----- new run -----

test("a new run asks for no tool preview, and still starts with every choice", async () => {
  answers = { start_run: () => "demo-run", memory_games: () => games };
  const v = await open(newRunView);
  await v.press("Internal");
  const [, , game, menu] = v.page.all("cheat-box")[0].querySelectorAll("select");
  for (const [select, value] of [[game, "g2"], [menu, ""]] as const) {
    select.value = value;
    select.fire("change");
  }
  await v.press("Allow");
  v.page.all("goal")[0].type("Build it");
  await v.press("Start");
  const [{ request }] = asked("start_run");
  assert.deepEqual([request.goal, request.mode, request.game_id, request.menu_template], ["Build it", "internal", "g2", undefined]);
  assert.equal(asked("tool_profile").length, 0);
  assert.deepEqual(v.went, [{ view: "run", id: "demo-run" }]);

  // Choosing no menu is a choice too, so the next form does not go back to the default.
  assert.equal(JSON.parse(local.values.draft2).menuTemplate, "");
  assert.equal((await open(newRunView)).page.all("cheat-box")[0].querySelectorAll("select")[3].value, "");
});

test("the Cheat Bench is always in view, and each cheat mode is sent and remembered", async () => {
  answers = { start_run: () => "demo-run" };
  delete local.values.draft2;
  const chosen = (v: Awaited<ReturnType<typeof open>>) => v.page.all("cheat-bench")[0].all("seg")[0].all("on").map((b) => b.textContent);
  assert.deepEqual(chosen(await open(newRunView)), ["External"]);
  // External comes last, so it is chosen here and not only the default.
  for (const [label, mode] of [["Internal", "internal"], ["DMA", "dma"], ["External", "external"]]) {
    const v = await open(newRunView);
    await v.press(label);
    assert.deepEqual(chosen(v), [label]);
    const bench = v.page.all("cheat-bench")[0];
    assert.equal(bench.querySelector("h2")!.textContent, "Cheat Bench");
    assert.equal(bench.hidden, false);
    // Nothing folds it away: it is neither a fold itself nor inside one.
    assert.equal(bench.tag, "section");
    assert.equal(bench.querySelectorAll("summary").length, 0);
    assert.ok(v.page.querySelectorAll("details").every((fold) => !fold.all("cheat-bench").length));
    if (mode === "external") {
      const driver = bench.all("field").find((f) => f.children[0].textContent === "External memory driver")!.querySelector("select")!;
      driver.value = "ironshield";
      driver.fire("change");
    }
    await v.press("Start");
    assert.equal(asked("start_run")[0].request.mode, mode);
    assert.deepEqual(chosen(await open(newRunView)), [label]);
  }
  delete local.values.draft2;
});

test("the External page chooses its trusted overlay provider", async () => {
  answers = { start_run: () => "demo-run" };
  delete local.values.draft2;
  const v = await open(newRunView);
  const field = v.page.all("cheat-box")[0].all("field").find((f) => f.children[0].textContent === "Trusted overlay provider")!;
  const select = field.querySelector("select")!;
  assert.equal(field.hidden, false);
  assert.equal(select.value, "nvidia");
  select.value = "discord";
  select.fire("change");
  const driver = v.page.all("cheat-box")[0].all("field").find((f) => f.children[0].textContent === "External memory driver")!.querySelector("select")!;
  assert.equal(driver.value, "");
  await v.press("Start");
  assert.match(v.text("err"), /Select a memory driver/);
  assert.equal(asked("start_run").length, 0);
  driver.value = "ironshield";
  driver.fire("change");
  await v.press("Start");
  assert.equal(asked("start_run")[0].request.overlay_provider, "discord");
  assert.equal(asked("start_run")[0].request.runtime_driver, "ironshield");
  const reopened = await open(newRunView);
  assert.equal(reopened.page.all("cheat-box")[0].all("field").find((f) => f.children[0].textContent === "Trusted overlay provider")!.querySelector("select")!.value, "discord");
  assert.equal(reopened.page.all("cheat-box")[0].all("field").find((f) => f.children[0].textContent === "External memory driver")!.querySelector("select")!.value, "ironshield");
  await reopened.press("Internal");
  assert.equal(reopened.page.all("cheat-box")[0].all("field").find((f) => f.children[0].textContent === "Trusted overlay provider")!.hidden, true);
  assert.equal(reopened.page.all("cheat-box")[0].all("field").find((f) => f.children[0].textContent === "External memory driver")!.hidden, true);
  delete local.values.draft2;
});

test("DMA hides the overlay, driver, and game folder fields, and the other modes bring back theirs", async () => {
  answers = {};
  delete local.values.draft2;
  const labels = ["Trusted overlay provider", "External memory driver", "Game folder (read only)"];
  const hidden = (v: Awaited<ReturnType<typeof open>>) =>
    labels.map((label) => v.page.all("field").find((f) => f.children[0].textContent === label)!.hidden);
  const v = await open(newRunView);
  assert.deepEqual(hidden(v), [false, false, false]);
  await v.press("DMA");
  assert.deepEqual(hidden(v), [true, true, true]);
  assert.deepEqual(hidden(await open(newRunView)), [true, true, true], "a remembered DMA draft opens with them hidden");
  await v.press("Internal");
  assert.deepEqual(hidden(v), [true, true, false]);
  await v.press("External");
  assert.deepEqual(hidden(v), [false, false, false]);
  delete local.values.draft2;

  // A field is a flex box, which would show in spite of `hidden` without this rule.
  const css = readFileSync(new URL("../style.css", import.meta.url), "utf8");
  assert.match(css, /\.field\[hidden\] \{ display: none; \}/);
});

test("the External page chooses a personal runtime driver", async () => {
  answers = {
    start_run: () => "demo-run",
    runtime_drivers: () => ({ drivers: [
      { id: "process", name: "Process", adapter: "process", source: "builtin" },
      { id: "personal-tvk", name: "Personal tvk", adapter: "ironshield", source: "user" },
    ], broken: [] }),
  };
  delete local.values.draft2;
  const v = await open(newRunView);
  const driver = v.page.all("cheat-box")[0].all("field").find((f) => f.children[0].textContent === "External memory driver")!.querySelector("select")!;
  driver.value = "personal-tvk";
  driver.fire("change");
  await v.press("Start");
  assert.equal(asked("start_run")[0].request.runtime_driver, "personal-tvk");
  assert.equal((await open(newRunView)).page.all("cheat-box")[0].all("field").find((f) => f.children[0].textContent === "External memory driver")!.querySelector("select")!.value, "personal-tvk");
  delete local.values.draft2;
});

test("a broken saved draft gives an empty form", async () => {
  answers = {};
  local.values.draft2 = "{not json";
  const v = await open(newRunView);
  assert.equal(v.page.all("goal")[0].value, "");
  delete local.values.draft2;
});

test("the DMA helper warning opens System in Settings", async () => {
  answers = {};
  const v = await open(newRunView);
  await v.press("DMA");
  await v.press("Set it up in Settings");
  assert.deepEqual(v.went, [{ view: "settings" }]);
  assert.equal(session.values["settings-tab"], "system");
  delete local.values.draft2;
});

test("first-run setup leads to the model keys and is not shown again", () => {
  const went: any[] = [];
  const app = { go: (route: any) => went.push(route) } as any;
  openOnboarding(app);
  openOnboarding(app);
  const body = document.body as unknown as FakeElement;
  assert.equal(body.all("onboard-overlay").length, 1, "it opens once");
  body.all("onboard-overlay")[0].querySelectorAll("button").find((b) => b.textContent === "Choose model")!.fire("click");
  assert.deepEqual(went, [{ view: "settings" }]);
  assert.equal(session.values["settings-tab"], "keys");
  assert.equal(local.values["makingrest.onboarding"], "1");
  assert.equal(body.all("onboard-overlay").length, 0);
});

test("New run uses one model until Multi-model is turned on for it", async () => {
  const defaults = await preview("get_defaults");
  const kept = local.values.draft2;
  local.values.draft2 = JSON.stringify({ goal: "Build it", mode: "internal", moreOpen: true, oneModel: false, executor: "" });
  const start = async (executor: string | null, on: boolean) => {
    answers = { get_defaults: () => ({ ...defaults, model: "fake", executor }), start_run: () => "r1" };
    const v = await open(newRunView);
    const field = v.page.all("field").find((f) => f.children[0].textContent === "Multi-model")!;
    const box = field.querySelector("input")! as any;
    assert.ok(!box.checked, "it starts off");
    assert.ok(field.children.at(-1)!.hidden);
    if (on) {
      box.checked = true;
      box.fire("change");
      assert.ok(!field.children.at(-1)!.hidden);
    }
    await v.press("Start");
    return { v, sent: asked("start_run").map(({ request }) => [request.executor, request.no_executor]) };
  };
  assert.deepEqual((await start("openrouter:saved", false)).sent, [[undefined, true]]);
  assert.deepEqual((await start("openrouter:saved", true)).sent, [["openrouter:saved", false]]);
  assert.deepEqual((await start("openrouter:saved", false)).sent, [[undefined, true]], "the next run is not split");
  const none = await start(null, true);
  assert.deepEqual(none.sent, []);
  assert.match(none.v.text("err"), /Choose an executor/);
  if (kept === undefined) delete local.values.draft2; else local.values.draft2 = kept;
});

// ----- settings -----

async function settingsTab(tab: string) {
  session.values["settings-tab"] = tab;
  return open(settingsView);
}
const fold = (page: FakeElement, name: string) =>
  page.all("settings-fold").find((f) => f.children[0].textContent === name)!;

test("unsaved settings are asked about before another tab or page", async () => {
  answers = { save_defaults: ({ defaults }) => defaults };
  const v = await settingsTab("model");
  assert.ok(v.mayLeave());
  assert.deepEqual(questions, [], "nothing was changed");

  const effort = v.page.querySelectorAll("select").find((s) => s.children.some((o) => o.textContent === "Extra high"))!;
  effort.value = "high";
  effort.fire("change");
  confirmed = false;
  assert.ok(!v.mayLeave());
  await v.tab("Keys");
  assert.equal(v.page.all("tabs")[0].all("on")[0].textContent, "Model");
  await v.press("Save");
  assert.equal(asked("save_defaults")[0].defaults.effort, "high");
  questions = [];
  await v.tab("Keys");
  assert.equal(v.page.all("tabs")[0].all("on")[0].textContent, "Keys");
  assert.deepEqual(questions, []);
});

test("lists stay editable after a save, and what is typed next is unsaved again", async () => {
  answers = { save_defaults: ({ defaults }) => defaults };
  const v = await settingsTab("behavior");
  const checks = fold(v.page, "Checking the work").all("rows")[0];
  const add = () => checks.querySelectorAll("button").find((b) => b.textContent === "+ Add")!.fire("click");
  add();
  assert.ok(v.mayLeave() && !questions.length, "an empty row is no change");
  checks.querySelector("input")!.type("cargo test");
  await v.press("Save");
  add();
  checks.querySelectorAll("input")[1].type("npm test");
  confirmed = false;
  assert.ok(!v.mayLeave());
  await v.press("Save");
  assert.deepEqual(asked("save_defaults").map((a) => a.defaults.checks), [["cargo test"], ["cargo test", "npm test"]]);
  assert.ok(v.mayLeave());
});

test("switching the visual check off is an unsaved change", async () => {
  const defaults = await preview("get_defaults");
  answers = { get_defaults: () => ({ ...defaults, visual_checks: ["a green message"] }), save_defaults: ({ defaults }) => defaults };
  const v = await settingsTab("behavior");
  const box = fold(v.page, "Checking the work").querySelectorAll("input").find((i) => (i as any).checked)!;
  (box as any).checked = false;
  box.fire("change");
  confirmed = false;
  assert.ok(!v.mayLeave());
  await v.press("Save");
  assert.deepEqual(asked("save_defaults")[0].defaults.visual_checks, []);
  assert.ok(v.mayLeave());
});

test("a settings tab that loads late does not replace the one opened since", async () => {
  answers = {};
  const defaults = later<unknown>();
  answers.get_defaults = () => defaults.promise;
  const v = await settingsTab("model");
  await v.tab("Keys");
  await defaults.give(await preview("get_defaults"));
  assert.ok(v.page.all("key-row").length > 0);
  assert.ok(!v.page.querySelectorAll("button").some((b) => b.textContent === "Extra high"));
});

/** The Drivers page on a store that keeps what is saved. */
async function driversPage(saved: any[] = [], broken: any[] = []) {
  answers = {
    runtime_drivers: () => ({ drivers: [
      { id: "process", name: "Process", adapter: "process", source: "builtin" },
      { id: "ironshield", name: "Ironshield (tvk.sys)", adapter: "ironshield", source: "https://example.com/ironshield" },
      ...saved,
    ], broken }),
    runtime_driver_save: ({ driver, replace }) => {
      const made = { ...driver, source: "user" };
      if (replace) saved = saved.map((d) => d.id === driver.id ? made : d);
      else saved = [...saved, made];
      return made;
    },
    runtime_driver_delete: ({ id }) => { saved = saved.filter((d) => d.id !== id); return null; },
  };
  const v = await settingsTab("drivers");
  return {
    ...v,
    labels: () => v.page.all("field").map((f) => f.children[0].textContent),
    name: () => v.page.all("field")[0].querySelector("input")!,
    buttons: () => v.page.querySelectorAll("button").map((b) => b.textContent).filter((b) => /driver|Cancel|Edit|Remove/.test(b) && b !== "Drivers"),
    rows: () => v.page.all("driver-row").map((r) => r.all("set-title")[0].textContent),
  };
}

test("the Drivers page lists the built-in drivers and opens its form only when asked", async () => {
  const v = await driversPage();
  assert.deepEqual(v.rows(), ["Ironshield (tvk.sys)"]);
  assert.deepEqual(v.buttons(), ["Add driver"], "a built-in driver cannot be edited or removed");
  assert.deepEqual(v.labels(), []);
  assert.match(v.text("hint"), /own driver files/);

  await v.press("Add driver");
  assert.deepEqual(v.labels(), ["Driver name", "Driver folder"], "only a name and folder are needed");
  assert.equal(v.page.querySelectorAll("select").length, 0);
  assert.deepEqual(v.buttons(), ["Save driver", "Cancel"]);
  assert.doesNotMatch(v.page.textContent, /runtime/i);

  v.name().type("Half typed");
  await v.press("Cancel");
  assert.deepEqual(v.labels(), []);
  await v.press("Add driver");
  assert.equal(v.name().value, "", "Cancel empties the form");
  assert.deepEqual(asked("runtime_driver_save"), []);
});

test("a new driver uploads its folder under an id made from its name", async () => {
  for (const [name, id] of [["  My Driver ", "my-driver"], ["--Caf\u00e9 #2 (test)!", "cafe-2-test"], ["a".repeat(63) + " b", "a".repeat(63)]]) {
    const v = await driversPage();
    answers["plugin:dialog|open"] = () => "D:\\Drivers\\Cracked";
    await v.press("Add driver");
    v.name().type(name);
    await v.press("Save driver");
    assert.match(v.text("err"), /Choose the folder/);
    await v.press("Browse");
    assert.equal(asked("plugin:dialog|open")[0].options.directory, true);
    await v.press("Save driver");
    assert.deepEqual(asked("runtime_driver_save"), [{ driver: { id, name: name.trim(), adapter: "custom", folder: "D:\\Drivers\\Cracked" }, replace: false }]);
    assert.deepEqual(v.labels(), [], "the form closes after a save");
    assert.equal(v.rows().at(-1), name.trim());
  }
});

test("a driver name that cannot be used says why and saves nothing", async () => {
  const v = await driversPage([{ id: "mine", name: "Mine", adapter: "ironshield", source: "user" }], [{ id: "bad", path: "bad.json", error: "runtime driver is broken" }]);
  assert.doesNotMatch(v.page.textContent, /runtime/i);
  answers["plugin:dialog|open"] = () => "D:\\Drivers\\Cracked";
  await v.press("Add driver");
  await v.press("Browse");
  for (const [name, reason] of [["  ", /Enter a name/], ["!?.", /letter or number/], ["MINE!", /already used/], ["Process", /already used/], ["Bad", /already used/]] as const) {
    v.name().type(name);
    await v.press("Save driver");
    assert.match(v.text("err"), reason);
    assert.equal(v.name().value, name);
  }
  assert.deepEqual(asked("runtime_driver_save"), []);

  answers.runtime_driver_save = fail("runtime driver `con` is reserved");
  v.name().type("Con");
  await v.press("Save driver");
  assert.equal(v.text("err"), "driver `con` is reserved");
  assert.equal(v.name().value, "Con", "a failed save keeps the form open");
});

test("editing a driver keeps its id and adapter, and removing it closes its form", async () => {
  for (const adapter of ["process", "ironshield"]) {
    const v = await driversPage([{ id: "old_id", name: "Old", adapter, source: "user" }]);
    await v.press("Edit");
    assert.equal(v.name().value, "Old");
    assert.deepEqual(v.labels(), ["Driver name", "Driver folder"]);
    v.name().type("Renamed");
    await v.press("Save driver");
    assert.deepEqual(asked("runtime_driver_save"), [{ driver: { id: "old_id", name: "Renamed", adapter, folder: undefined }, replace: true }]);
    assert.deepEqual(v.labels(), []);
    assert.equal(v.rows().at(-1), "Renamed");

    await v.press("Edit");
    confirmed = false;
    await v.press("Remove");
    assert.deepEqual(asked("runtime_driver_delete"), []);
    confirmed = true;
    await v.press("Remove");
    assert.deepEqual(questions, ["Remove Renamed?", "Remove Renamed?"]);
    assert.deepEqual(asked("runtime_driver_delete"), [{ id: "old_id" }]);
    assert.deepEqual(v.labels(), []);
    assert.equal(v.rows().length, 1);
  }
});

test("the System page has no diagnostic logs export", async () => {
  answers = {};
  const v = await settingsTab("system");
  assert.ok(v.page.all("ready-card").length > 0);
  assert.doesNotMatch(v.page.textContent, /diagnostic/i);
});

test("the executor is under a closed Multi-model part of Model, and effort is not", async () => {
  answers = {};
  const v = await settingsTab("model");
  const titles = (el: FakeElement) => el.all("set-title").map((t) => t.textContent);
  const multi = fold(v.page, "Multi-model");
  assert.ok(!(multi as any).open);
  assert.deepEqual(titles(multi), ["Executor", "Executor effort"]);
  const model = v.page.querySelectorAll("section").filter((s) => !s.hidden).at(-1)!;
  assert.deepEqual(titles(model), ["Default model", "Effort", "Executor", "Executor effort"]);
  assert.equal((await settingsTab("behavior")).page.all("settings-fold").some((f) => f.children[0].textContent === "Multi-model"), false);
});

// ----- DMA helper -----

const { dmaHelperCard } = await load<typeof import("./readiness.ts")>("./readiness.ts");
const helper = "192.168.1.20:43655";
const waiting = { paired: false, reachable: true, status: "awaiting_pairing", endpoint: helper };
async function dmaCard() {
  local.setItem("dma-endpoint", helper);
  const v = await open(() => dmaHelperCard());
  local.removeItem("dma-endpoint");
  return v;
}

test("a DMA helper that waits to be paired shows its code without pressing Pair", async () => {
  answers = { agent_status: () => waiting, agent_pair_start: () => ({ code: "123456" }) };
  const v = await dmaCard();
  assert.match(v.text("dma-code"), /Pair code 123456/);
  assert.equal(v.text("pill"), "Pairing");
  assert.deepEqual(asked("agent_pair_start").map((a) => a.endpoint), [helper]);
  assert.deepEqual(asked("agent_pair_confirm"), [], "only a person confirms");
});

test("a code that is still good is shown again, not replaced", async () => {
  answers = { agent_status: () => ({ ...waiting, pair_code: "654321" }) };
  const v = await dmaCard();
  assert.match(v.text("dma-code"), /Pair code 654321/);
  await v.press("Check");
  assert.match(v.text("dma-code"), /Pair code 654321/);
  assert.deepEqual(asked("agent_pair_start"), []);
});

test("Pair during a check that is getting a code does not start pairing twice", async () => {
  const start = later<{ code: string }>();
  answers = { agent_status: () => waiting, agent_pair_start: () => start.promise };
  const v = await dmaCard();
  await v.press("Pair");
  await start.give({ code: "222333" });
  assert.match(v.text("dma-code"), /Pair code 222333/);
  assert.equal(asked("agent_pair_start").length, 1);
});

test("pairing is not started for a changed helper, or right after Unpair", async () => {
  answers = { agent_status: () => ({ ...waiting, identity_changed: true }) };
  const changed = await dmaCard();
  assert.match(changed.page.textContent, /not the one you paired before/);
  assert.deepEqual(asked("agent_pair_start"), []);

  answers = { agent_status: () => ({ paired: true, reachable: true, status: "paired", endpoint: helper }) };
  const v = await dmaCard();
  answers = { agent_status: () => waiting };
  await v.press("Unpair");
  assert.equal(v.text("dma-code"), "Unpaired.");
  assert.match(v.page.textContent, /waiting to be paired\. Press Pair/);
  assert.deepEqual(asked("agent_pair_start"), []);
});

test("an old code goes away when the helper stops answering", async () => {
  answers = { agent_status: () => ({ ...waiting, pair_code: "654321" }) };
  const v = await dmaCard();
  answers = {
    agent_status: () => ({ paired: false, reachable: false, status: "unreachable", failure: { code: "AgentUnreachable", message: "no answer in time", fix: "start it" } }),
  };
  await v.press("Check");
  assert.equal(v.text("dma-code"), "");
  assert.match(v.page.textContent, /no answer in time/);
});

test("key boxes are styled like the other text boxes", () => {
  const css = readFileSync(new URL("../style.css", import.meta.url), "utf8");
  const rule = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .map(([, selectors, body]) => ({ selectors: selectors.split(",").map((s) => s.trim()), body }))
    .find((r) => r.selectors.includes("input[type=password]"));
  assert.ok(rule, "no rule styles password inputs");
  assert.ok(rule.selectors.includes("input[type=text]"));
  assert.match(rule.body, /background:.*border:/);
});
