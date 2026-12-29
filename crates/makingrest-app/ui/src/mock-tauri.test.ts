// The menu builder and the named bridge calls on the backend of the ?mock=1 preview, so they
// keep working there.
import test from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import type { BridgeConfig, MenuAiResult, MenuTemplateList, NamedBridge } from "./api";
import { validateTemplate } from "./menu-model.ts";
import { FakeElement } from "./test-dom.ts";

Object.assign(document, {
  body: new FakeElement("body"), querySelector: () => null, addEventListener() {}, removeEventListener() {},
});
Object.assign(globalThis, {
  // Toasts are never taken down, so no timer keeps the test alive.
  window: { setTimeout: () => 0, addEventListener() {}, removeEventListener() {} },
  localStorage: { getItem: () => null, setItem() {} },
  confirm: () => true,
});

async function load<T>(path: string): Promise<T> {
  const file = fileURLToPath(new URL(path, import.meta.url));
  return (await runnerImport<T>(file, { configFile: false, logLevel: "error" })).module;
}
await load("./mock-tauri.ts");
const { api } = await load<typeof import("./api.ts")>("./api.ts");
const { menuBuilderView } = await load<typeof import("./views/menu-builder.ts")>("./views/menu-builder.ts");
const invoke = (command: string, args?: unknown) => (window as any).__TAURI_INTERNALS__.invoke(command, args);
const settled = () => new Promise((done) => setImmediate(done));

/** The Menus page as it opens. The preview's store lasts from one to the next. */
async function builder() {
  const page = menuBuilderView({ onLeave() {}, beforeLeave() {}, go() {} } as any) as unknown as FakeElement;
  await settled();
  const text = (cls: string) => page.all(cls).map((e) => e.textContent).join("|");
  return {
    page, text,
    names: () => page.all("mb-template").map((t) => t.textContent),
    ids: () => page.all("mb-widget").map((w) => w.dataset.id),
    problems: () => page.all("mb-problem").map((p) => p.textContent),
    press: async (label: string) => {
      const button = page.querySelectorAll("button").find((b) => b.textContent === label);
      assert.ok(button, `no button "${label}"`);
      button.fire("click");
      await settled();
    },
    ask: async (request: string) => {
      page.all("mb-ai-input")[0].type(request, false);
      page.all("mb-ai-send")[0].fire("click");
      await settled();
    },
  };
}

test("the sample menu opens without problems, and a save lasts", async () => {
  const b = await builder();
  assert.deepEqual(b.ids(), ["panel", "group", "health", "speed"]);
  assert.deepEqual(b.problems(), []);
  b.page.all("mb-name")[0].type("Edited menu");
  await b.press("Save");
  assert.equal(b.text("mb-status"), "Saved");
  assert.equal((await builder()).page.all("mb-name")[0].value, "Edited menu");
});

test("a build check passes the sample and shows the workbench's warnings", async () => {
  const b = await builder();
  await b.press("Check build");
  assert.equal(b.text("mb-status"), "Ready to build");

  b.page.all("mb-widget").find((w) => w.dataset.id === "speed")!.fire("pointerdown", { button: 0 });
  b.page.all("mb-prop").find((p) => p.children[0].textContent === "Step")!.querySelector("input")!.type("50");
  await b.press("Check build");
  assert.equal(b.text("mb-status"), "Ready to build, with 1 warning");
  assert.deepEqual(b.problems(), ["slider `speed` step (50) is larger than its whole range 1..10"]);
});

test("a duplicate opens under its own id and can be deleted, but the default cannot", async () => {
  const b = await builder();
  const before = b.names().length;
  await b.press("Duplicate template");
  assert.equal(b.text("mb-status"), "Duplicated");
  assert.equal(b.names().length, before + 1);
  const { templates }: MenuTemplateList = await invoke("menu_templates");
  assert.deepEqual(templates.map((t) => t.id), ["default", "edited-menu-copy"]);
  assert.deepEqual(templates[1].widgets, templates[0].widgets);

  await b.press("Delete template");
  assert.equal((await builder()).names().length, before);
  await assert.rejects(invoke("menu_template_delete", { id: "default" }), (e) => /MenuTemplateBuiltIn/.test(String(e)));
});

test("the AI helper edits the open menu, and its reply can be undone and saved", async () => {
  const b = await builder();
  const before = b.ids();
  await b.press("AI helper");
  await b.ask("Add a colour picker");
  assert.match(b.text("mb-ai-bubble"), /Add a colour picker\|Added "Colour" below the other bricks\./);
  assert.deepEqual(b.ids(), [...before, "color-picker-1"]);
  await b.press("Undo");
  assert.deepEqual(b.ids(), before);
  await b.press("Redo");
  await b.press("Save");
  assert.equal(b.text("mb-status"), "Saved");
});

test("every starter gets its own valid menu, and the same one each time", async () => {
  const b = await builder();
  await b.press("AI helper");
  const starters = b.page.all("mb-ai-starter").map((s) => s.textContent);
  const { templates }: MenuTemplateList = await invoke("menu_templates");
  const names = new Set<string>();
  for (const content of starters) {
    const ask = (): Promise<MenuAiResult> =>
      invoke("menu_ai_chat", { request: { messages: [{ role: "user", content }], template: templates[0], model: null } });
    const result = await ask();
    assert.deepEqual(validateTemplate(result.template!), [], content);
    assert.equal(result.model, "openrouter:test");
    assert.deepEqual(await ask(), result);
    names.add(result.template!.name);
  }
  assert.equal(names.size, 4);

  await b.press(starters[0]);
  assert.match(b.text("mb-ai-bubble"), /Built an aimbot and ESP menu/);
  assert.ok(b.ids().includes("aim-key"));
  await b.press("Check build");
  assert.equal(b.text("mb-status"), "Ready to build");
});

test("what the backend refuses fails with its message", async () => {
  const { templates }: MenuTemplateList = await invoke("menu_templates");
  const refused = (command: string, args: unknown, message: RegExp) =>
    assert.rejects(invoke(command, args), (e) => typeof e === "string" && message.test(e));
  await refused("menu_template_save", { template: { ...templates[0], schema: 1 } }, /MenuTemplateInvalid: .*supports schema 2/);
  await refused("menu_template_check", { id: "gone" }, /`gone` was not found/);
  await refused("menu_template_duplicate", { id: "gone", name: null }, /`gone` was not found/);
});

const bridge = (id: string, config: Partial<BridgeConfig> = {}): NamedBridge => ({
  id, name: `Bridge ${id}`,
  config: { executable: `C:\\Tools\\${id}.exe`, args: [], timeout_ms: 5000, max_message_bytes: 16_777_216, ...config },
});

test("named bridges are added at the end, updated in place, and removed", async () => {
  assert.deepEqual(await api.bridgeCatalogList(), []);
  const [one, two] = [bridge("one"), bridge("two", { args: ["", " a b "] })];
  assert.deepEqual(await api.bridgeCatalogSave(one), [one]);
  assert.deepEqual(await api.bridgeCatalogSave(two), [one, two]);

  const renamed = { ...one, name: "Renamed" };
  const saved = await api.bridgeCatalogSave(renamed);
  assert.deepEqual(saved, [renamed, two]);
  // What came back is a copy, so editing it saves nothing.
  saved[1].config.args.push("changed");
  assert.deepEqual(await api.bridgeCatalogList(), [renamed, two]);

  assert.deepEqual(await api.bridgeCatalogRemove("one"), [two]);
  assert.deepEqual(await api.bridgeCatalogRemove("two"), []);
});

test("a refused bridge change fails with the backend's message and changes nothing", async () => {
  const kept = await api.bridgeCatalogSave(bridge("kept"));
  const refused = (change: Promise<unknown>, message: RegExp) =>
    assert.rejects(change, (e) => typeof e === "string" && message.test(e));
  await refused(api.bridgeCatalogSave(bridge("Bad Id")), /^BridgeCatalogInvalid: .*`Bad Id` is not a safe slug/);
  await refused(api.bridgeCatalogSave({ ...bridge("kept"), name: "  " }), /^BridgeCatalogInvalid: .*has no name/);
  for (const [config, message] of [
    [{ executable: "bridge.exe" }, /not an absolute path/],
    [{ executable: "C:\\Tools\\bridge.CMD" }, /is a batch file/],
    [{ timeout_ms: 0 }, /timeout of 0 ms is out of range/],
    [{ max_message_bytes: 4095 }, /limit of 4095 bytes is out of range/],
  ] as const) {
    await refused(api.bridgeCatalogSave(bridge("kept", config)), /^BridgeConfigInvalid: bridge `kept`: /);
    await refused(api.bridgeCatalogSave(bridge("kept", config)), message);
  }
  await refused(api.bridgeCatalogRemove("gone"), /no bridge with the id `gone`/);
  assert.deepEqual(await api.bridgeCatalogList(), kept);
  await api.bridgeCatalogRemove("kept");
});
