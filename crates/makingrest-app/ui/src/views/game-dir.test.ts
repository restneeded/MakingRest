// The game folder on the New run and run pages, and the run page's tool call counts, on the
// backend of the ?mock=1 preview.
import test from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import { FakeElement } from "../test-dom.ts";

const stored: Record<string, string> = {};
Object.assign(FakeElement.prototype, { scrollTo() {}, removeAttribute() {} });
Object.assign(document, {
  body: new FakeElement("body"), hidden: false, querySelector: () => null, addEventListener() {}, removeEventListener() {},
});
Object.assign(globalThis, {
  // Nothing here waits on a timer, so none keeps the test alive.
  window: { setTimeout: () => 0, setInterval: () => 0, addEventListener() {}, removeEventListener() {} },
  localStorage: { getItem: (key: string) => stored[key] ?? null, setItem: (key: string, value: string) => { stored[key] = value; } },
});

async function load<T>(path: string): Promise<T> {
  const file = fileURLToPath(new URL(path, import.meta.url));
  return (await runnerImport<T>(file, { configFile: false, logLevel: "error" })).module;
}
await load("../mock-tauri.ts");
const { newRunView } = await load<typeof import("./new-run.ts")>("./new-run.ts");
const { runView } = await load<typeof import("./run.ts")>("./run.ts");

// The preview's backend, with what was asked of it kept, and answers a test can set.
const backend = (window as any).__TAURI_INTERNALS__;
const preview = backend.invoke;
let calls: { command: string; args: any }[] = [];
let answers: Record<string, (args: any) => unknown> = {};
backend.invoke = async (command: string, args: any) => {
  calls.push({ command, args });
  return answers[command] ? answers[command](args) : preview(command, args);
};
const asked = (command: string) => calls.filter((c) => c.command === command).map((c) => c.args);
const settled = async () => { for (let i = 0; i < 5; i++) await new Promise((done) => setImmediate(done)); };

async function open(view: (app: any) => HTMLElement) {
  calls = [];
  const app = { overview: { desktop_dir: "C:\\Desktop" }, go() {}, refreshSide() {}, onLeave() {}, beforeLeave() {} };
  const page = view(app) as unknown as FakeElement;
  await settled();
  const button = (label: string, from = page) => {
    const found = from.querySelectorAll("button").find((b) => b.textContent === label);
    assert.ok(found, `no button "${label}"`);
    return found;
  };
  return { page, button, press: async (label: string, from = page) => { button(label, from).fire("click"); await settled(); } };
}

async function newRun() {
  const view = await open(newRunView);
  const field = view.page.all("field").find((f) => f.children[0].textContent === "Game folder (read only)")!;
  return { ...view, field, box: field.querySelector("input")! };
}

async function stoppedRun(gameDir: string | null) {
  const detail = await preview("run_detail", { id: "demo-run" });
  answers.run_detail = () => ({ ...detail, summary: { ...detail.summary, game_dir: gameDir } });
  const view = await open((app) => runView(app, "demo-run"));
  const box = view.page.all("resume-game")[0];
  return { ...view, box, field: box?.parent as FakeElement, meta: view.page.all("meta")[0].textContent };
}

test("a new run is started with the picked game folder, which the next one remembers", async () => {
  answers = { "plugin:dialog|open": () => "D:\\Games\\Demo", start_run: () => "demo-run" };
  let v = await newRun();
  assert.equal(v.box.value, "");
  await v.press("Browse", v.field);
  assert.equal(v.box.value, "D:\\Games\\Demo");
  assert.equal(asked("plugin:dialog|open")[0].options.directory, true);
  await v.press("Start");
  assert.equal(asked("start_run")[0].request.game_dir, "D:\\Games\\Demo");

  v = await newRun();
  assert.equal(v.box.value, "D:\\Games\\Demo");
  // Closing the picker without a choice keeps the folder.
  answers["plugin:dialog|open"] = () => null;
  await v.press("Browse", v.field);
  assert.equal(v.box.value, "D:\\Games\\Demo");
});

test("a cleared game folder is not sent and stays cleared", async () => {
  answers = { start_run: () => "demo-run" };
  let v = await newRun();
  v.box.type("D:\\Games\\Demo");
  v.box.type("");
  await v.press("Start");
  assert.equal(asked("start_run")[0].request.game_dir, "");
  v = await newRun();
  assert.equal(v.box.value, "");
});

test("a refused game folder is explained and left in the box", async () => {
  answers = { start_run: () => { throw "The game folder D:\\Gone does not exist or is not a folder."; } };
  const v = await newRun();
  v.box.type("D:\\Gone");
  await v.press("Start");
  assert.match(v.page.all("err").map((e) => e.textContent).join(), /D:\\Gone does not exist/);
  assert.equal(v.box.value, "D:\\Gone");
});

test("run details name the game folder, when there is one", async () => {
  answers = {};
  assert.match((await stoppedRun("D:\\Games\\Demo")).meta, /Game folderD:\\Games\\Demo/);
  const without = await stoppedRun(null);
  assert.doesNotMatch(without.meta, /Game folder/);
  assert.equal(without.box.value, "");
});

test("the top bar and the end of the run say whose tool calls they count", async () => {
  answers = {};
  // No executor is in the events shown, as when a long run opens at its newest part, so
  // only the metrics tell of them.
  const { page } = await open((app) => runView(app, "demo-spent"));
  assert.match(page.textContent, /420 tool calls \(359 by executors\)/);
  assert.match(page.textContent, /50 steps, 61 tool calls by the planner/);

  const alone = await open((app) => runView(app, "demo-run"));
  assert.match(alone.page.textContent, /2 steps \u00b7 1 tool calls \u00b7/);
});

test("a resume keeps or changes the work folder", async () => {
  answers = { "plugin:dialog|open": () => "E:\\Moved", resume_run: () => "demo-run", send_message: () => ({ queued: false, continued: true }) };
  const stopped = async () => {
    const v = await stoppedRun("D:\\Games\\Demo");
    const work = v.page.all("resume-work")[0];
    return { ...v, work, workField: work.parent as FakeElement };
  };
  const kept = await stopped();
  assert.equal(kept.work.value, "C:\\Projects\\Demo");
  await kept.press("Resume");
  assert.equal(asked("resume_run")[0].request.workdir, undefined);

  // A run always works somewhere, so an empty box changes nothing.
  const emptied = await stopped();
  emptied.work.type("");
  await emptied.press("Resume");
  assert.equal(asked("resume_run")[0].request.workdir, undefined);

  const changed = await stopped();
  await changed.press("Browse", changed.workField);
  assert.equal(asked("plugin:dialog|open")[0].options.directory, true);
  assert.equal(asked("plugin:dialog|open")[0].options.defaultPath, "C:\\Projects\\Demo");
  assert.equal(changed.work.value, "E:\\Moved");
  await changed.press("Resume");
  assert.equal(asked("resume_run")[0].request.workdir, "E:\\Moved");
  assert.equal(asked("resume_run")[0].request.game_dir, undefined);

  const told = await stopped();
  told.work.type("E:\\Moved");
  told.page.all("say-input")[0].type("go on");
  await told.press("Send");
  assert.equal(asked("send_message")[0].workdir, "E:\\Moved");
  assert.equal(asked("send_message")[0].gameDir, null);
});

test("a refused work folder is explained and left in the box", async () => {
  answers = { resume_run: () => { throw "The work folder D:\\Gone does not exist or is not a folder."; } };
  const v = await stoppedRun(null);
  v.page.all("resume-work")[0].type("D:\\Gone");
  await v.press("Resume");
  assert.match((document.body as unknown as FakeElement).children.at(-1)!.textContent, /D:\\Gone does not exist/);
  assert.equal(v.page.all("resume-work")[0].value, "D:\\Gone");
});

test("a run that is going does not offer another game folder", async () => {
  const detail = await preview("run_detail", { id: "demo-run" });
  answers = { run_detail: () => ({ ...detail, summary: { ...detail.summary, live: true } }) };
  const { page } = await open((app) => runView(app, "demo-run"));
  assert.equal(page.all("resume-game").length, 0);
  assert.equal(page.all("resume-work").length, 0);
});

test("a resume keeps, changes, or clears the game folder", async () => {
  answers = { "plugin:dialog|open": () => "E:\\Other", resume_run: () => "demo-run" };
  const kept = await stoppedRun("D:\\Games\\Demo");
  assert.equal(kept.box.value, "D:\\Games\\Demo");
  await kept.press("Resume");
  assert.equal(asked("resume_run")[0].request.game_dir, undefined);

  const changed = await stoppedRun("D:\\Games\\Demo");
  await changed.press("Browse", changed.field);
  assert.equal(asked("plugin:dialog|open")[0].options.defaultPath, "D:\\Games\\Demo");
  assert.equal(changed.box.value, "E:\\Other");
  await changed.press("Resume");
  assert.equal(asked("resume_run")[0].request.game_dir, "E:\\Other");

  const cleared = await stoppedRun("D:\\Games\\Demo");
  cleared.box.type("");
  await cleared.press("Resume");
  assert.equal(asked("resume_run")[0].request.game_dir, "");
});

test("a refused folder on a resume stays in the box, and a message takes the change too", async () => {
  answers = { resume_run: () => { throw "The game folder D:\\Gone does not exist or is not a folder."; } };
  const v = await stoppedRun(null);
  v.box.type("D:\\Gone");
  await v.press("Resume");
  assert.match((document.body as unknown as FakeElement).children.at(-1)!.textContent, /D:\\Gone does not exist/);
  assert.equal(v.page.all("resume-game")[0].value, "D:\\Gone");

  answers.send_message = () => ({ queued: false, continued: true });
  v.box.type("D:\\Games\\Demo");
  v.page.all("say-input")[0].type("go on");
  await v.press("Send");
  assert.equal(asked("send_message")[0].gameDir, "D:\\Games\\Demo");
});
