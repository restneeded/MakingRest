// Moving between pages, on the backend of the ?mock=1 preview.
import test from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import { FakeElement } from "./test-dom.ts";

let confirmed = true;
let questions = 0;
const root = new FakeElement("div");
const kept = new Map<string, string>();
const store = { getItem: (k: string) => kept.get(k) ?? null, setItem: (k: string, v: string) => { kept.set(k, v); }, removeItem: (k: string) => { kept.delete(k); } };
Object.assign(FakeElement.prototype, { scrollTo() {}, removeAttribute() {} });
Object.assign(document, {
  body: new FakeElement("body"), documentElement: new FakeElement("html"), hidden: false,
  getElementById: () => root, querySelector: () => null, addEventListener() {}, removeEventListener() {},
});
Object.assign(globalThis, {
  // The page refreshes its sidebar for as long as it is open, which would keep the test alive.
  setInterval: () => 0,
  window: {
    setTimeout: () => 0, clearTimeout() {}, setInterval: () => 0, addEventListener() {}, removeEventListener() {},
    confirm: () => { questions += 1; return confirmed; },
  },
  localStorage: store, sessionStorage: store, location: { search: "" },
});

const load = (path: string) => runnerImport(fileURLToPath(new URL(path, import.meta.url)), {
  configFile: false, logLevel: "error",
  // Nothing is drawn, so every style sheet is an empty module.
  plugins: [{
    name: "no-styles", enforce: "pre",
    resolveId: (id: string) => (id.endsWith(".css") ? "\0style" : undefined),
    load: (id: string) => (id === "\0style" ? "" : undefined),
  }],
});
await load("./mock-tauri.ts");
const calls: string[] = [];
const backend = (window as any).__TAURI_INTERNALS__;
const preview = backend.invoke;
backend.invoke = (command: string, args: any) => { calls.push(command); return preview(command, args); };
await load("./main.ts");
const settled = async () => { for (let i = 0; i < 10; i++) await new Promise((done) => setImmediate(done)); };
await settled();

const go = async (label: string) => {
  root.all("nav")[0].children.find((b) => b.textContent === label)!.fire("click");
  await settled();
};
const page = () => root.all("nav")[0].all("on")[0].textContent;

test("the sidebar asks for the running runs only", () => {
  assert.ok(calls.includes("active_runs"));
  assert.ok(!calls.includes("list_runs"));
});

test("a name given in the list shows in the sidebar at once", async () => {
  const now = backend.invoke;
  backend.invoke = async (command: string, args: any) => command === "active_runs"
    ? (await preview("list_runs")).slice(0, 1).map((r: any) => ({ ...r, live: true })) : now(command, args);
  await go("Runs");
  const rename = async (name: string) => {
    root.all("rename-btn")[0].fire("click");
    const box = root.all("rename-box")[0].querySelector("input")!;
    box.value = name;
    box.fire("keydown", { key: "Enter" });
    await settled();
    return root.all("run-chip")[0].all("g")[0].textContent;
  };
  assert.equal(await rename("Aim menu"), "Aim menu");
  assert.equal(await rename(""), "Create a player cheat menu");
  backend.invoke = now;
});

test("a menu with unsaved changes is left only when that is confirmed", async () => {
  await go("Menus");
  await go("Runs");
  assert.equal(page(), "Runs");
  assert.equal(questions, 0, "a saved menu needs no question");

  await go("Menus");
  root.all("mb-name")[0].type("Edited");
  confirmed = false;
  await go("Runs");
  assert.deepEqual([page(), questions], ["Menus", 1]);
  assert.equal(root.all("mb-name")[0].value, "Edited", "the edit is still there");

  confirmed = true;
  await go("Runs");
  assert.deepEqual([page(), questions], ["Runs", 2]);
  await go("Memory");
  assert.deepEqual([page(), questions], ["Memory", 2], "the question goes with the page");
});

test("the app opens on the update when that did not finish", async () => {
  backend.invoke = async (command: string, args: any) => {
    const answer = await preview(command, args);
    return command !== "update_status" ? answer
      : { ...answer, last: { version: "2.1.0", ok: false, message: "The disk is full.", log: "install.log" } };
  };
  await load("./main.ts");
  await settled();
  assert.equal(page(), "Settings");
  assert.match(root.textContent, /The update to 2\.1\.0 did not finish\. The disk is full\./);
});