// The "Claude Code (local)" card of Settings, Keys, with the app's answers made up here.
import test from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import type { ClaudeSetup, Provider } from "../api";
import { FakeElement } from "../test-dom.ts";

let timers: (() => void)[] = [];
let calls: [command: string, args: unknown][] = [];
let connected = true;
let answers: Record<string, () => unknown> = {};
Object.defineProperty(FakeElement.prototype, "isConnected", { get: () => connected });
const body = new FakeElement("body");
Object.assign(document, { body, querySelector: (s: string) => body.querySelectorAll(s)[0] ?? null });
Object.assign(globalThis, {
  window: {
    setTimeout: (fn: () => void) => timers.push(fn),
    __TAURI_INTERNALS__: {
      invoke: async (command: string, args: unknown) => {
        calls.push([command, args]);
        return structuredClone(await answers[command]());
      },
    },
  },
});
// One import for all, because the card and the model list share what is known of Claude Code.
const entry = fileURLToPath(new URL("./claude.entry.ts", import.meta.url)).replaceAll("\\", "/");
const { api, claudeCard, keyProblem, label, describe } = (await runnerImport<any>("virtual:claude-test", {
  configFile: false,
  logLevel: "error",
  plugins: [{
    name: "claude-test",
    resolveId: (id: string) => (id === "virtual:claude-test" ? entry : null),
    load: (id: string) => (id === entry
      ? `export { api } from "../api"; export { claudeCard } from "./claude"; export { keyProblem, label, describe } from "../models";`
      : null),
  }],
})).module;

const settled = async () => { for (let i = 0; i < 10; i++) await new Promise((done) => setImmediate(done)); };
const setup = (changes: Partial<ClaudeSetup>): ClaudeSetup => ({ state: "not_installed", version: null, plan: null, account: null, working: false, ...changes });
const commands = () => calls.map(([command]) => command);

async function open(first: ClaudeSetup) {
  timers = [];
  calls = [];
  connected = true;
  answers = { claude_status: () => first, list_models: () => [] };
  const card = claudeCard() as unknown as FakeElement;
  await settled();
  const buttons = () => card.querySelectorAll("button");
  return {
    buttons: () => buttons().map((b) => b.textContent),
    pill: () => card.all("pill")[0].textContent,
    text: () => card.all("ready-title")[0].textContent,
    all: () => card.textContent,
    error: () => card.all("err")[0].textContent,
    press: async (name: string) => {
      const found = buttons().find((b) => b.textContent === name);
      assert.ok(found, `no button "${name}"`);
      found.fire("click");
      await settled();
    },
    tick: async () => { const due = timers; timers = []; due.forEach((fn) => fn()); await settled(); },
  };
}

test("each state offers the step that is missing", async () => {
  for (const [state, pill, buttons] of [
    ["not_installed", "Not installed", ["Install Claude Code", "Refresh status"]],
    ["not_signed_in", "Not signed in", ["Sign in", "Refresh status"]],
    ["unknown", "Not known", ["Update Claude Code", "Refresh status"]],
    ["ready", "Ready", ["Refresh status"]],
  ] as const) {
    const c = await open(setup({ state }));
    assert.equal(c.pill(), pill);
    assert.deepEqual(c.buttons(), buttons);
    assert.deepEqual(commands(), ["claude_status"], "opening the card starts nothing");
    assert.equal(timers.length, 0, "nothing goes on, so nothing is polled");
  }
});

test("any account Claude Code has is ready, and the card says which", async () => {
  for (const [account, plan, words] of [
    ["plan", "max", /Signed in with a Max plan\./],
    ["plan", null, /Signed in with a Claude plan\./],
    ["api_key", null, /Using an API key, which is billed by use\./],
    ["bedrock", null, /Using Amazon Bedrock\./],
    ["vertex", null, /Using Google Vertex AI\./],
    ["foundry", null, /Using Microsoft Foundry\./],
    ["other", null, /Signed in\./],
  ] as const) {
    const c = await open(setup({ state: "ready", account, plan }));
    assert.equal(c.pill(), "Ready");
    assert.match(c.text(), words);
    assert.deepEqual(c.buttons(), ["Refresh status"], "no other sign in is asked for");
    assert.equal(keyProblem("claude-agent:opus", [{ name: "claude-agent", key_source: "none" }]), "");
  }
});

test("the card says what is run and by whom it is not endorsed", async () => {
  const c = await open(setup({}));
  assert.match(c.all(), /Claude Code \(local\)/);
  assert.match(c.all(), /runs the unmodified Claude Code program/);
  assert.match(c.all(), /not made or endorsed by Anthropic/);
  assert.doesNotMatch(c.all(), /Claude Agent/);
});

test("one press installs, signs in, and is followed until it is ready", async () => {
  const c = await open(setup({}));
  answers.claude_setup = () => setup({ working: true });
  await c.press("Install Claude Code");
  assert.deepEqual(calls.at(-1), ["claude_setup", { step: "install" }]);
  assert.match(c.text(), /terminal that opened/);
  assert.deepEqual(c.buttons(), ["Refresh status"], "a second terminal is not offered");

  answers.claude_status = () => setup({ state: "not_signed_in", version: "2.1.358", working: true });
  await c.tick();
  assert.equal(c.pill(), "Not signed in");
  answers.claude_status = () => setup({ state: "ready", version: "2.1.358", plan: "pro", account: "plan" });
  await c.tick();
  assert.equal(c.pill(), "Ready");
  assert.match(c.text(), /with a Pro plan.*2\.1\.358/);
  const asked = calls.length;
  await c.tick();
  assert.equal(calls.length, asked, "it stops asking once it is ready");
});

test("a terminal closed too early brings the button back", async () => {
  const c = await open(setup({ state: "not_signed_in" }));
  answers.claude_setup = () => setup({ state: "not_signed_in", working: true });
  await c.press("Sign in");
  assert.deepEqual(calls.at(-1), ["claude_setup", { step: "sign_in" }]);
  answers.claude_status = () => setup({ state: "not_signed_in" });
  await c.tick();
  assert.deepEqual(c.buttons(), ["Sign in", "Refresh status"]);
});

test("a terminal that does not open says why", async () => {
  const c = await open(setup({ state: "not_signed_in" }));
  answers.claude_setup = () => { throw "Could not open a terminal: access denied."; };
  await c.press("Sign in");
  assert.equal(c.error(), "Could not open a terminal: access denied.");
  assert.deepEqual(c.buttons(), ["Sign in", "Refresh status"]);
  assert.equal(timers.length, 0);
});

test("a card that was left asks no more", async () => {
  const c = await open(setup({ state: "not_signed_in", working: true }));
  assert.equal(timers.length, 1);
  connected = false;
  await c.tick();
  assert.deepEqual(commands(), ["claude_status"]);
});

test("its models need no key, only the setup", async () => {
  const providers = [{ name: "claude-agent", kind: "claude_agent", key_source: "none", about: "Claude" }] as Provider[];
  const spec = "claude-agent:opus";
  await open(setup({ state: "not_signed_in" }));
  assert.match(keyProblem(spec, providers), /Set up Claude Code in Settings/);
  assert.equal(label(describe(spec, providers), providers), "Claude Opus (through Claude Code, setup needed)");

  // Signing in changes which models there are, so the list is asked for again.
  await api.catalog();
  await api.catalog();
  answers.claude_status = () => setup({ state: "ready" });
  await api.claudeStatus();
  await api.catalog();
  assert.equal(commands().filter((c) => c === "list_models").length, 2);
  assert.equal(keyProblem(spec, providers), "");
  assert.equal(label(describe(spec, providers), providers), "Claude Opus (through Claude Code)");
  assert.equal(describe("claude-agent:us.anthropic.claude-opus-5-6", providers).name, "Claude Opus 5.6");
});
