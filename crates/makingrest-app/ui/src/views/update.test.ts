// The "App update" card of Settings, System, with the app's answers made up here.
import test from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import type { UpdateStatus } from "../api";
import { FakeElement } from "../test-dom.ts";

let timers: (() => void)[] = [];
let calls: string[] = [];
let questions: string[] = [];
let confirmed = true;
let connected = true;
let answers: Record<string, () => unknown> = {};
Object.defineProperty(FakeElement.prototype, "isConnected", { get: () => connected });
const body = new FakeElement("body");
Object.assign(document, { body, querySelector: (s: string) => body.querySelectorAll(s)[0] ?? null });
Object.assign(globalThis, {
  window: {
    setTimeout: (fn: () => void) => timers.push(fn),
    confirm: (text: string) => { questions.push(text); return confirmed; },
    __TAURI_INTERNALS__: {
      invoke: async (command: string) => { calls.push(command); return structuredClone(await answers[command]()); },
    },
  },
});
const file = fileURLToPath(new URL("./update.ts", import.meta.url));
const { announceUpdate, updateCard } = (await runnerImport<typeof import("./update.ts")>(file, { configFile: false, logLevel: "error" })).module;

const settled = async () => { for (let i = 0; i < 10; i++) await new Promise((done) => setImmediate(done)); };
const status = (changes: Partial<UpdateStatus>): UpdateStatus => ({
  supported: true, phase: "idle", current: "2.0.4", latest: null, received: 0, size: 0, error: null, last: null, ...changes,
});
const newer = { latest: "2.1.0", size: 400e6 };
const fail = (message: string) => () => { throw message; };

async function open(first: UpdateStatus) {
  timers = [];
  calls = [];
  questions = [];
  confirmed = true;
  connected = true;
  answers = { update_status: () => first, active_runs: () => [] };
  const card = updateCard("2.0.4") as unknown as FakeElement;
  await settled();
  const buttons = () => card.querySelectorAll("button");
  return {
    card,
    buttons: () => buttons().map((b) => b.textContent),
    button: (label: string) => buttons().find((b) => b.textContent === label),
    pill: () => card.all("pill")[0].textContent,
    text: () => card.all("ready-title")[0].textContent,
    error: () => card.all("err")[0].textContent,
    bar: () => card.all("update-bar")[0],
    press: async (label: string) => {
      const found = buttons().find((b) => b.textContent === label);
      assert.ok(found, `no button "${label}"`);
      found.fire("click");
      await settled();
    },
    tick: async () => { const due = timers; timers = []; due.forEach((fn) => fn()); await settled(); },
  };
}

test("opening the card shows the version and asks GitHub nothing", async () => {
  const c = await open(status({}));
  assert.match(c.text(), /MakingRest 2\.0\.4/);
  assert.deepEqual(calls, ["update_status"]);
  assert.deepEqual(c.buttons(), ["Check for updates"]);
  assert.equal(timers.length, 0, "nothing goes on, so nothing is polled");
});

test("a check shows that it runs, and then that the app is up to date", async () => {
  const c = await open(status({}));
  let give!: (s: UpdateStatus) => void;
  answers.update_check = () => new Promise((done) => { give = done; });
  await c.press("Check for updates");
  assert.equal(c.pill(), "Checking");
  assert.deepEqual(c.buttons(), []);
  give(status({ phase: "current", latest: "2.0.4" }));
  await settled();
  assert.equal(c.pill(), "Up to date");
  assert.deepEqual(c.buttons(), ["Check again"]);

  answers.update_check = () => status({ phase: "current", latest: "2.0.3" });
  await c.press("Check again");
  assert.match(c.text(), /newer than the latest release, 2\.0\.3/);
  assert.deepEqual(c.buttons(), ["Check again"], "an older release is not offered");
});

test("a failed check says why and can be tried again", async () => {
  const c = await open(status({}));
  answers.update_check = () => status({ error: "Could not reach GitHub: connection failed." });
  await c.press("Check for updates");
  assert.equal(c.error(), "Could not reach GitHub: connection failed.");
  assert.deepEqual(c.buttons(), ["Check for updates"]);
});

test("a download shows its progress, is verified, and is installed when asked", async () => {
  const c = await open(status({ phase: "available", ...newer }));
  assert.match(c.text(), /2\.1\.0 is out\. The download is 400 MB/);
  answers.update_download = () => status({ phase: "downloading", ...newer });
  await c.press("Download update");
  assert.equal(c.bar().hidden, false);
  const cancel = c.button("Cancel");

  answers.update_status = () => status({ phase: "downloading", ...newer, received: 100e6 });
  await c.tick();
  assert.match(c.text(), /100 MB of 400 MB/);
  assert.equal(c.bar().children[0].style.width, "25%");
  assert.equal(c.button("Cancel"), cancel, "the button is not replaced while it may be pressed");

  answers.update_status = () => status({ phase: "verifying", ...newer, received: 400e6 });
  await c.tick();
  assert.equal(c.pill(), "Verifying");
  answers.update_status = () => status({ phase: "ready", ...newer, received: 400e6 });
  await c.tick();
  assert.equal(c.pill(), "Ready to install");
  assert.equal(c.bar().hidden, true);
  assert.equal(timers.length, 0);
  assert.ok(!calls.includes("update_install"), "it is not installed by itself");

  // Not answered: the app closes once the installer runs.
  answers.update_install = () => new Promise(() => {});
  answers.update_status = () => status({ phase: "installing", ...newer });
  await c.press("Install and restart");
  assert.ok(calls.includes("update_install"));
  assert.equal(c.pill(), "Installing", "shown while the installer checks itself");
  assert.match(c.text(), /This window closes .* opens again by itself/);
  assert.equal(c.bar().hidden, false);
  assert.ok(c.bar().classList.contains("busy"));
  assert.deepEqual(c.buttons(), []);
  assert.deepEqual(questions, []);
});

test("a cancelled download can be started again", async () => {
  const c = await open(status({ phase: "downloading", ...newer, received: 1e6 }));
  answers.update_cancel = () => status({ phase: "cancelling", ...newer });
  await c.press("Cancel");
  assert.equal(c.pill(), "Cancelling");
  answers.update_status = () => status({ phase: "available", ...newer });
  await c.tick();
  assert.equal(c.error(), "");
  assert.deepEqual(c.buttons(), ["Download update", "Check again"]);
});

test("a checksum mismatch is shown and offers no install", async () => {
  const c = await open(status({ phase: "verifying", ...newer }));
  answers.update_status = () => status({ phase: "available", ...newer, error: "The download does not match its published checksum, so it was deleted. Try again." });
  await c.tick();
  assert.match(c.error(), /does not match/);
  assert.equal(c.button("Install and restart"), undefined);
});

test("an installer that does not start says why and stays ready", async () => {
  const c = await open(status({ phase: "ready", ...newer }));
  answers.update_install = fail("Could not start the installer: blocked");
  await c.press("Install and restart");
  assert.equal(c.error(), "Could not start the installer: blocked");
  assert.deepEqual(c.buttons(), ["Install and restart", "Check again"]);
});

const last = (changes = {}) => ({ version: "2.1.0", ok: true, message: null, log: "C:\\updates\\last-install.log", ...changes });

test("a finished update is told once, and needs no page", async () => {
  const done = status({ current: "2.1.0", last: last() });
  assert.equal(announceUpdate(done), false);
  assert.match(document.body.textContent!, /MakingRest was updated to 2\.1\.0/);
  const c = await open(done);
  assert.match(c.card.textContent, /Updated to 2\.1\.0\./);
  assert.doesNotMatch(c.card.textContent, /last-install\.log/);
  assert.equal(announceUpdate(status({})), false, "an ordinary start says nothing");
});

test("a failed update opens the card, which says why and where the log is", async () => {
  const failed = status({ last: last({ ok: false, message: "The disk is full." }) });
  assert.equal(announceUpdate(failed), true);
  const c = await open(failed);
  assert.match(c.card.textContent, /The update to 2\.1\.0 did not finish\. The disk is full\./);
  assert.match(c.card.textContent, /last-install\.log/);
  assert.deepEqual(c.buttons(), ["Check for updates"]);
  answers.update_check = () => status({ phase: "ready", ...newer, current: "2.1.0", last: failed.last });
  await c.press("Check for updates");
  assert.deepEqual(c.buttons(), ["Install and restart", "Check again"], "it can be installed again");
});

test("an update that worked but for something says so", async () => {
  const warned = status({ current: "2.1.0", last: last({ message: "No PATH." }) });
  assert.equal(announceUpdate(warned), true);
  assert.match((await open(warned)).card.textContent, /Updated to 2\.1\.0, but: No PATH\./);
});

test("an app opened during an install shows it", async () => {
  const c = await open(status({ phase: "installing", latest: "2.1.0" }));
  assert.equal(announceUpdate(status({ phase: "installing" })), true);
  assert.equal(c.pill(), "Installing");
  assert.equal(timers.length, 1, "and asks until it is done");
});

test("installing while a run works is asked about first", async () => {
  const c = await open(status({ phase: "ready", ...newer }));
  answers.active_runs = () => [{}];
  confirmed = false;
  await c.press("Install and restart");
  assert.match(questions[0], /A run is still working/);
  assert.ok(!calls.includes("update_install"));
  assert.deepEqual(c.buttons(), ["Install and restart", "Check again"]);
});

test("a card that is gone stops asking", async () => {
  const c = await open(status({ phase: "downloading", ...newer }));
  connected = false;
  calls = [];
  await c.tick();
  assert.deepEqual(calls, []);
});

test("another platform has no update buttons", async () => {
  const c = await open(status({ supported: false }));
  assert.match(c.text(), /Only the Windows app/);
  assert.deepEqual(c.buttons(), []);
});
