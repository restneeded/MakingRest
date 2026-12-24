// The menu builder with its AI pane, against a backend made of promises the tests settle.
import test from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { runnerImport } from "vite";
import type { MenuTemplate } from "../api";
import { addWidget, blankTemplate, clone } from "../menu-model.ts";
import { FakeElement } from "../test-dom.ts";

/** What the page asked the backend for, by command. A command without an answer waits. */
let calls: { command: string; args: any; settle: (value: unknown) => void }[] = [];
let answers: Record<string, (args: any) => unknown> = {};

Object.assign(document, {
  body: new FakeElement("body"), querySelector: () => null, addEventListener() {}, removeEventListener() {},
});
Object.assign(globalThis, {
  window: {
    // Toasts are never taken down, so no timer keeps the test alive.
    setTimeout: () => 0, addEventListener() {}, removeEventListener() {},
    __TAURI_INTERNALS__: {
      invoke: (command: string, args: any) => new Promise((settle) => {
        calls.push({ command, args: clone(args ?? null), settle });
        if (answers[command]) settle(answers[command](args));
      }),
    },
  },
  confirm: () => true,
});

const { module } = await runnerImport<typeof import("./menu-builder.ts")>(
  fileURLToPath(new URL("./menu-builder.ts", import.meta.url)), { configFile: false, logLevel: "error" });

function menu(id: string, name: string): MenuTemplate {
  const template = blankTemplate(id, name);
  addWidget(template, "slider", { x: 20, y: 20, w: 200, h: 36 });
  return template;
}
const settled = () => new Promise((done) => setImmediate(done));

async function builder(broken: { id: string; path: string; error: string }[] = []) {
  calls = [];
  answers = {
    menu_templates: () => ({ templates: [menu("default", "Default menu"), menu("other", "Other")], broken }),
    settings: () => ({ default_model: "test:model", providers: [] }),
  };
  const leave: (() => void)[] = [];
  const page = module.menuBuilderView({
    onLeave: (fn: () => void) => leave.push(fn), beforeLeave() {}, go() {},
  } as any) as unknown as FakeElement;
  await settled();
  const button = (text: string) => {
    const found = page.querySelectorAll("button").find((b) => b.textContent === text);
    assert.ok(found, `no button "${text}"`);
    return found;
  };
  const field = (name: string) => page.all("mb-prop").find((p) => p.children[0].textContent === name)!;
  const input = (name: string) => field(name).querySelector("input")!;
  const asked = (command: string) => calls.filter((c) => c.command === command);
  return {
    page, leave, button, field, input, asked,
    text: (cls: string) => page.all(cls).map((e) => e.textContent).join("|"),
    open: (name: string) => page.all("mb-template").find((t) => t.textContent.startsWith(name))!.fire("click"),
    select: () => page.all("mb-widget")[0].fire("pointerdown", { button: 0 }),
    widgets: () => page.all("mb-widget").map((w) => w.dataset.id),
    rename: (name: string) => page.all("mb-name")[0].type(name),
    /** Asks the AI helper and returns how to give its reply. */
    ask: async () => {
      button("AI helper").fire("click");
      await settled();
      page.all("mb-ai-starter")[0].fire("click");
      const call = asked("menu_ai_chat").at(-1)!;
      return async () => {
        const template = blankTemplate("ai", "AI menu");
        addWidget(template, "label", { x: 20, y: 20, w: 100, h: 28 });
        call.settle({ reply: "Built it.", template, model: "test:model" });
        await settled();
      };
    },
  };
}

test("a bad range marks its brick and field as it is typed, and blocks saving until it is fixed", async () => {
  const b = await builder();
  b.select();
  b.input("Max").type("0", false);
  const brick = b.page.all("mb-widget")[0];
  assert.ok(brick.classList.contains("has-error"));
  assert.match(brick.title, /max \(0\) must be greater than min \(0\)/);
  assert.ok(b.field("Max").classList.contains("has-error"));
  assert.match(b.field("Max").all("mb-field-note")[0].textContent, /greater than min/);
  assert.ok(!b.field("Min").classList.contains("has-error"));
  assert.equal(b.text("mb-status"), "1 problem to fix");

  b.input("Step").type("-1");
  assert.equal(b.page.all("mb-problem").length, 2, "every problem is listed");
  b.button("Save").fire("click");
  await settled();
  assert.equal(b.asked("menu_template_save").length, 0);
  assert.equal(b.text("mb-status"), "Not saved: 2 problems to fix");

  b.input("Max").type("20");
  b.input("Step").type("1");
  assert.ok(!b.page.all("mb-widget")[0].classList.contains("has-error"));
  assert.equal(b.page.all("mb-problem").length, 0);
  answers.menu_template_save = ({ template }) => template;
  b.button("Save").fire("click");
  await settled();
  assert.equal(b.asked("menu_template_save")[0].args.template.widgets[0].max, 20);
  assert.equal(b.text("mb-status"), "Saved");
});

test("an invalid style colour is marked instead of being dropped", async () => {
  const b = await builder();
  const accent = () => b.field("Accent").all("mono")[0];
  accent().type("gold");
  assert.ok(b.field("Accent").classList.contains("has-error"));
  b.button("Save").fire("click");
  assert.equal(b.asked("menu_template_save").length, 0);
  accent().type("#FFCC00");
  assert.ok(!b.field("Accent").classList.contains("has-error"));
});

test("each field undoes its own edit", async () => {
  const b = await builder();
  b.select();
  b.input("Max").type("20");
  b.input("Default").type("15");
  b.button("Undo").fire("click");
  assert.deepEqual([b.input("Max").value, b.input("Default").value], ["20", "5"]);
});

test("broken files are shown beside the good templates, and their ids are not reused", async () => {
  const b = await builder([{ id: "untitled-menu", path: "C:\\s\\menu-templates\\untitled-menu.json", error: "not JSON" }]);
  assert.equal(b.page.all("mb-template").length, 2);
  assert.match(b.text("mb-broken"), /1 menu file could not be read.*untitled-menu\.json.*not JSON/);
  b.button("+ New").fire("click");
  answers.menu_template_save = ({ template }) => template;
  b.button("Save").fire("click");
  await settled();
  assert.equal(b.asked("menu_template_save")[0].args.template.id, "untitled-menu-2");
});

test("an AI reply to the menu as it still is applies at once, as one undoable edit", async () => {
  const b = await builder();
  const reply = await b.ask();
  await reply();
  assert.deepEqual(b.widgets(), ["label-1"]);
  assert.equal(b.page.all("waiting").length, 0);
  b.button("Undo").fire("click");
  assert.deepEqual(b.widgets(), ["slider-1"]);
});

test("an AI reply waits for confirmation when the menu was edited meanwhile", async () => {
  const b = await builder();
  const reply = await b.ask();
  b.rename("Mine");
  await reply();
  assert.deepEqual(b.widgets(), ["slider-1"]);
  assert.match(b.text("waiting"), /"Mine" was edited after you asked/);
  b.button('Replace "Mine"').fire("click");
  assert.deepEqual(b.widgets(), ["label-1"]);
  assert.equal(b.page.all("waiting").length, 0);
  b.button("Undo").fire("click");
  assert.deepEqual(b.widgets(), ["slider-1"]);
});

test("an AI reply is not applied to another template, and can be discarded", async () => {
  const b = await builder();
  const reply = await b.ask();
  b.open("Other");
  await reply();
  assert.deepEqual(b.widgets(), ["slider-1"]);
  assert.match(b.text("waiting"), /made for "Default menu", and "Other" is open now/);

  // The confirmation is for the menu it names, not for one opened after it.
  const replace = b.button('Replace "Other"');
  b.open("Default menu");
  replace.fire("click");
  assert.deepEqual(b.widgets(), ["slider-1"]);
  b.button('Replace "Default menu"');
  b.button("Discard reply").fire("click");
  assert.equal(b.page.all("waiting").length, 0);
  assert.deepEqual(b.widgets(), ["slider-1"]);
});

test("an AI reply after leaving the builder changes nothing", async () => {
  const b = await builder();
  const reply = await b.ask();
  b.leave.forEach((fn) => fn());
  const toasts = document.body.childNodes.length;
  await reply();
  assert.equal(document.body.childNodes.length, toasts);
});

test("edits made while a save runs stay, unsaved", async () => {
  const b = await builder();
  b.rename("First");
  b.button("Save").fire("click");
  b.rename("Second");
  const save = b.asked("menu_template_save")[0];
  save.settle(save.args.template);
  await settled();
  assert.equal(b.page.all("mb-name")[0].value, "Second");
  assert.match(b.text("mb-status"), /^Unsaved/);
});
