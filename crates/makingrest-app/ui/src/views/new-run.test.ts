// The New run page: a goal, its images and Start, with the interview in between. The commands it
// calls are answered here, or by the backend of the ?mock=1 preview.
import test, { beforeEach } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import type { InterviewQuestion, RunInterviewRequest, StartRequest } from "../api.ts";
import { blankDraft, startRequest } from "../run-draft.ts";
import { FakeElement } from "../test-dom.ts";

let stored: Record<string, string> = {};
let storageUsed: string[] = [];
Object.assign(FakeElement.prototype, { scrollTo() {}, removeAttribute() {} });
Object.assign(document, {
  body: new FakeElement("body"), hidden: false, querySelector: () => null, addEventListener() {}, removeEventListener() {},
});
Object.assign(globalThis, {
  window: { setTimeout: () => 0, setInterval: () => 0, addEventListener() {}, removeEventListener() {} },
  localStorage: {
    getItem: (key: string) => { storageUsed.push(key); return stored[key] ?? null; },
    setItem: (key: string, value: string) => { storageUsed.push(key); stored[key] = value; },
  },
});

async function load<T>(path: string): Promise<T> {
  const file = fileURLToPath(new URL(path, import.meta.url));
  return (await runnerImport<T>(file, { configFile: false, logLevel: "error" })).module;
}
await load("../mock-tauri.ts");
const { newRunView } = await load<typeof import("./new-run.ts")>("./new-run.ts");

const backend = (window as any).__TAURI_INTERNALS__;
const preview = backend.invoke;
// The page's own handler of an event, so a test can send it one.
backend.transformCallback = (handler: unknown) => handler;
let calls: { command: string; args: any }[] = [];
let answers: Record<string, (args: any) => unknown> = {};
backend.invoke = async (command: string, args: any) => {
  // An event handler cannot be copied, and what was sent must not change afterwards.
  calls.push({ command, args: command.startsWith("plugin:event|") ? args : structuredClone(args) });
  return answers[command] ? answers[command](args) : preview(command, args);
};
const asked = (command: string) => calls.filter((c) => c.command === command).map((c) => c.args);
const interviews = (): RunInterviewRequest[] => asked("run_interview").map((a) => a.request);
const started = (): StartRequest[] => asked("start_run").map((a) => a.request);
const settled = async () => { for (let i = 0; i < 10; i++) await new Promise((done) => setImmediate(done)); };

beforeEach(() => { calls = []; answers = {}; stored = {}; storageUsed = []; });

async function open() {
  const went: unknown[] = [];
  const app = { overview: {}, go: (route: unknown) => went.push(route), refreshSide() {}, onLeave() {}, beforeLeave() {} };
  const page = newRunView(app as any) as unknown as FakeElement;
  await settled();
  const labels = () => page.querySelectorAll("button").map((b) => b.textContent);
  const button = (label: string) => {
    const found = page.querySelectorAll("button").find((b) => b.textContent === label);
    assert.ok(found, `no button "${label}" in ${labels()}`);
    return found;
  };
  return {
    page, went, labels, button,
    goal: () => page.querySelector("textarea")!,
    prompts: () => page.all("field").map((f) => f.children[0].textContent),
    field: (prompt: string) => page.all("field").find((f) => f.children[0].textContent === prompt)!.querySelector("input")!,
    error: () => page.all("err").map((e) => e.textContent).join("|"),
    press: async (label: string) => { button(label).fire("click"); await settled(); },
  };
}

const MODE: InterviewQuestion = { id: "mode", prompt: "Which mode?", options: ["external", "internal", "dma"] };
const WORKDIR: InterviewQuestion = { id: "workdir", prompt: "Which folder?", options: [] };
const DRIVER: InterviewQuestion = { id: "runtime_driver", prompt: "Which driver?", options: ["ironshield", "personal-tvk"] };
const ask = (...questions: InterviewQuestion[]) => ({ action: "ask", questions });
const start = (request: unknown) => ({ action: "start", request });

/** A request with every field set, unlike anything the page would build. */
const FULL: StartRequest = {
  goal: "Build it well", model: "openrouter:vendor/planner", workdir: "C:\\Work", game_dir: "D:\\Game",
  verify: ["cargo test"], visual: ["It opens"], windows: ["Demo"], processes: ["demo.exe"], full_screen: true,
  allow_control: true, no_allow_control: false, no_default_checks: true, max_steps: 40, max_time: "30m",
  git_checkpoints: true, monitor: "all", goal_images: ["C:\\a.png"], executor: "openrouter:vendor/executor", no_executor: false,
  mode: "dma", menu_template: "mine", game_id: "g2", remote_target: "C:\\Games\\demo.exe", remote_game_dir: "C:\\Games", local_desktop: false,
};

test("a complete interview starts one run with the full request it returned", async () => {
  const defaults = { ...await preview("get_defaults"), apps: ["game.exe"], checks: ["cargo test"] };
  answers = { get_defaults: () => defaults, run_interview: () => start(FULL), start_run: () => "r1" };
  const v = await open();
  v.goal().type("Build it");
  await v.press("Start");
  const request = structuredClone(startRequest({ ...blankDraft(), goal: "Build it", moreOpen: true }, defaults));
  assert.deepEqual(interviews(), [{ request, answers: [], asked: false }]);
  assert.deepEqual(started(), [FULL]);
  assert.deepEqual(v.went, [{ view: "run", id: "r1" }]);
});

test("answered questions start the run by themselves", async () => {
  answers = { run_interview: ({ request }) => request.asked ? start(FULL) : ask(MODE, WORKDIR), start_run: () => "r1" };
  const v = await open();
  v.goal().type("Build it");
  await v.press("Start");
  assert.deepEqual(v.prompts(), ["Which mode?", "Which folder?"]);
  assert.equal(v.page.querySelectorAll("textarea").length, 0);
  assert.deepEqual(started(), []);

  await v.press("internal");
  assert.equal(v.field("Which mode?").value, "internal");
  assert.deepEqual(v.page.all("on").map((b) => b.textContent), ["internal"]);
  v.field("Which folder?").type("C:\\Work");
  await v.press("Continue");
  const [first, second] = interviews();
  assert.deepEqual(second, { request: first.request, answers: [{ id: "mode", value: "internal" }, { id: "workdir", value: "C:\\Work" }], asked: true });
  assert.deepEqual(started(), [FULL]);
  assert.deepEqual(v.went, [{ view: "run", id: "r1" }]);
});

test("new questions are asked until the interview starts, with every answer so far", async () => {
  const replies = [ask(MODE, WORKDIR), ask(DRIVER), ask(DRIVER), start(FULL)];
  answers = { run_interview: () => replies.shift(), start_run: () => "r1" };
  const v = await open();
  v.goal().type("Build it");
  await v.press("Start");
  await v.press("external");
  await v.press("Continue");
  assert.deepEqual(v.prompts(), ["Which driver?"], "only the new questions are shown");
  await v.press("Continue");
  assert.deepEqual(v.prompts(), ["Which driver?"]);
  assert.deepEqual(started(), []);
  await v.press("personal-tvk");
  await v.press("Continue");

  const sent = interviews();
  assert.deepEqual(sent.map((s) => s.asked), [false, true, true, true]);
  for (const s of sent) assert.deepEqual(s.request, sent[0].request);
  const before = [{ id: "mode", value: "external" }, { id: "workdir", value: "" }];
  assert.deepEqual(sent.map((s) => s.answers), [
    [], before, [...before, { id: "runtime_driver", value: "" }], [...before, { id: "runtime_driver", value: "personal-tvk" }],
  ]);
  assert.deepEqual(started(), [FULL]);
});

test("a second Start or Continue while one is running does nothing", async () => {
  let give!: (value: unknown) => void;
  answers = { run_interview: () => new Promise((done) => { give = done; }), start_run: () => "r1" };
  const v = await open();
  v.goal().type("Build it");
  const first = v.button("Start");
  first.fire("click");
  first.fire("click");
  await settled();
  first.fire("click");
  assert.equal(first.disabled, true);
  assert.equal(interviews().length, 1);
  give(ask(WORKDIR));
  await settled();

  const next = v.button("Continue");
  next.fire("click");
  next.fire("click");
  await settled();
  next.fire("click");
  assert.equal(next.disabled, true);
  assert.equal(interviews().length, 2);
  give(start(FULL));
  await settled();
  assert.equal(started().length, 1);
});

test("Back edits the goal and forgets the answers", async () => {
  answers = { run_interview: () => ask(MODE) };
  const v = await open();
  v.goal().type("Build it");
  await v.press("Start");
  await v.press("dma");
  await v.press("Back");
  assert.deepEqual(v.prompts(), []);
  assert.equal(v.goal().value, "Build it");

  v.goal().type("Build it better");
  await v.press("Start");
  assert.equal(v.field("Which mode?").value, "");
  assert.deepEqual(v.page.all("on"), []);
  const sent = interviews();
  assert.deepEqual([sent[1].request.goal, sent[1].answers, sent[1].asked], ["Build it better", [], false]);
  assert.deepEqual(started(), []);
});

test("a failed interview or start says why, and can be tried again", async () => {
  const fail = (message: string) => () => { throw message; };
  answers = { run_interview: fail("the provider did not answer"), start_run: () => "r1" };
  const v = await open();
  v.goal().type("Build it");
  await v.press("Start");
  assert.equal(v.error(), "the provider did not answer");
  assert.equal(v.goal().value, "Build it");
  assert.deepEqual(started(), []);

  answers.run_interview = () => ask(WORKDIR);
  await v.press("Start");
  assert.equal(v.error(), "");
  v.field("Which folder?").type("C:\\Gone");
  answers.run_interview = fail("C:\\Gone does not exist");
  await v.press("Continue");
  assert.equal(v.error(), "C:\\Gone does not exist");
  assert.equal(v.field("Which folder?").value, "C:\\Gone");

  answers.run_interview = () => start(FULL);
  answers.start_run = fail("the run could not start");
  await v.press("Continue");
  assert.equal(v.error(), "the run could not start");
  assert.deepEqual(v.went, []);
  answers.start_run = () => "r1";
  await v.press("Continue");
  assert.deepEqual(v.went, [{ view: "run", id: "r1" }]);
});

test("the page is only a goal, its images and Start, and restores no draft", async () => {
  stored = { draft2: JSON.stringify({ goal: "An old goal", mode: "dma", model: "fake", moreOpen: true, runtimeDriver: "ironshield" }) };
  answers = { run_interview: () => start(FULL), start_run: () => "r1" };
  const v = await open();
  assert.deepEqual(v.labels(), ["+ Add images", "Start"]);
  assert.equal(v.page.querySelectorAll("textarea").length, 1);
  for (const tag of ["input", "select", "details", "summary"]) assert.equal(v.page.querySelectorAll(tag).length, 0, tag);
  assert.doesNotMatch(v.page.textContent, /Options|Cheat Bench|folder|model|mode|driver/i);
  assert.equal(v.goal().value, "");

  v.goal().type("Build it");
  await v.press("Start");
  const [{ request }] = interviews();
  assert.deepEqual([request.goal, request.mode, request.model, request.runtime_driver], ["Build it", "external", undefined, undefined]);
  assert.deepEqual(storageUsed, []);
});

test("picked and dropped images are shown, removed, and sent with the goal", async () => {
  answers = {
    "plugin:dialog|open": () => ["C:\\a.png", "C:\\b.jpg"], image_preview: ({ path }) => `data:${path}`,
    run_interview: () => ask(WORKDIR),
  };
  const v = await open();
  const names = () => v.page.all("goal-thumb").map((t) => t.all("n")[0].textContent);
  const drop = async (...paths: string[]) => {
    asked("plugin:event|listen").find((a) => a.event === "tauri://drag-drop").handler({ payload: { paths, position: { x: 0, y: 0 } } });
    await settled();
  };
  await v.press("+ Add images");
  await drop("C:\\c.webp", "C:\\a.png", "C:\\notes.txt");
  assert.deepEqual(names(), ["a.png", "b.jpg", "c.webp"]);
  assert.deepEqual(asked("image_preview").map((a) => a.path), ["C:\\a.png", "C:\\b.jpg", "C:\\c.webp"]);
  v.page.all("goal-thumb")[1].querySelector("button")!.fire("click");
  assert.deepEqual(names(), ["a.png", "c.webp"]);

  v.goal().type("Match these");
  await v.press("Start");
  assert.deepEqual(interviews()[0].request.goal_images, ["C:\\a.png", "C:\\c.webp"]);
  await drop("C:\\late.png");
  await v.press("Back");
  assert.deepEqual(names(), ["a.png", "c.webp"], "an image dropped on the questions is not added");
});

const INTENT_PROMPT = "Is this run for a game cheat or other work?";
const MODE_PROMPT = "Which mode should the run use?";
const WORKDIR_PROMPT = "Which folder should it work in? Leave it empty for the Desktop.";
const DRIVER_PROMPT = "External mode needs a runtime driver. Which one should it use?";

test("the preview asks for the intent, then a cheat's settings and driver, and starts its demo run", async () => {
  const v = await open();
  await v.press("Start");
  assert.deepEqual(v.prompts(), ["What should the run get done?"]);
  await v.press("Back");
  calls = [];

  v.goal().type("Build it");
  await v.press("Start");
  assert.deepEqual(v.prompts(), [INTENT_PROMPT]);
  assert.deepEqual(v.labels(), ["cheat", "other_work", "Continue", "Back"]);
  await v.press("Continue");
  assert.deepEqual(v.prompts(), [INTENT_PROMPT], "the intent has no default");
  await v.press("cheat");
  await v.press("Continue");
  assert.deepEqual(v.prompts(), [MODE_PROMPT, WORKDIR_PROMPT]);
  await v.press("external");
  await v.press("Continue");
  assert.deepEqual(v.prompts(), [DRIVER_PROMPT]);
  assert.deepEqual(started(), []);
  await v.press("ironshield");
  await v.press("Continue");

  const intent = { id: "work_intent", value: "cheat" };
  const settings = [intent, { id: "mode", value: "external" }, { id: "workdir", value: "" }];
  assert.deepEqual(interviews().map((s) => s.answers), [
    [], [{ id: "work_intent", value: "" }], [intent], settings, [...settings, { id: "runtime_driver", value: "ironshield" }],
  ]);
  assert.deepEqual(started().map((r) => [r.goal, r.work_intent, r.mode, r.runtime_driver]), [["Build it", "cheat", "external", "ironshield"]]);
  assert.deepEqual(v.went, [{ view: "run", id: "demo-run" }]);
});

test("the preview asks other work only for its folder, and starts it without cheat settings", async () => {
  // The first request comes with every cheat setting, to see them cleared.
  answers = { run_interview: ({ request }) => preview("run_interview", { request: { ...request, request: {
    ...FULL, ...request.request, mode: "external", game_dir: "D:\\Game", overlay_provider: "nvidia", runtime_driver: "ironshield",
    menu_template: "mine", game_id: "g2", remote_target: "C:\\Games\\demo.exe", remote_game_dir: "C:\\Games", local_desktop: true,
  } } }) };
  const v = await open();
  v.goal().type("Write a parser");
  await v.press("Start");
  assert.deepEqual(v.prompts(), [INTENT_PROMPT]);
  await v.press("other_work");
  await v.press("Continue");
  assert.deepEqual(v.prompts(), [WORKDIR_PROMPT]);
  v.field(WORKDIR_PROMPT).type("C:\\Work");
  await v.press("Continue");

  const intent = { id: "work_intent", value: "other_work" };
  assert.deepEqual(interviews().map((s) => s.answers), [[], [intent], [intent, { id: "workdir", value: "C:\\Work" }]]);
  assert.equal(started().length, 1);
  const [run] = started();
  assert.deepEqual([run.goal, run.work_intent, run.workdir, run.game_dir], ["Write a parser", "other_work", "C:\\Work", ""]);
  for (const key of ["mode", "runtime_driver", "overlay_provider", "menu_template", "game_id", "remote_target", "remote_game_dir", "local_desktop"] as const) {
    assert.equal(run[key], undefined, key);
  }
  assert.deepEqual(v.went, [{ view: "run", id: "demo-run" }]);
});
