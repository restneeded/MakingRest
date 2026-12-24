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
/** What the page listens for on the window during a drag. */
const dragging = new Map<string, (event: any) => void>();
/** The page's own keyboard shortcuts. */
let shortcut: (event: any) => void = () => {};

Object.assign(document, {
  body: new FakeElement("body"), querySelector: () => null, removeEventListener() {},
  addEventListener: (_: string, fn: (event: any) => void) => { shortcut = fn; },
});
Object.assign(globalThis, {
  window: {
    // Toasts are never taken down, so no timer keeps the test alive.
    setTimeout: () => 0,
    addEventListener: (name: string, fn: (event: any) => void) => dragging.set(name, fn),
    removeEventListener: (name: string) => dragging.delete(name),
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

async function builder(broken: { id: string; path: string; error: string }[] = [], first = menu("default", "Default menu")) {
  calls = [];
  answers = {
    menu_templates: () => ({ templates: [first, menu("other", "Other")], broken }),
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

function controls(): MenuTemplate {
  const template = blankTemplate("default", "Default menu");
  for (const kind of ["checkbox", "slider", "keybind", "combo", "button"] as const) {
    addWidget(template, kind, { x: 0, y: 0, w: 280, h: 36 });
  }
  return template;
}
const pressed = (code: string, more = {}) => ({ code, key: code, ...more });

test("the preview's controls work, and change neither the menu nor its undo history", async () => {
  const b = await builder([], controls());
  b.rename("Mine");
  b.button("Undo").fire("click");
  b.button("Save").fire("click");
  const [save] = b.asked("menu_template_save");
  save.settle(save.args.template);
  await settled();
  b.rename("Once more");
  b.button("Undo").fire("click");
  const history = () => [b.button("Undo").disabled, b.button("Redo").disabled, b.text("mb-status")];
  const before = history();

  b.button("Preview").fire("click");
  const states = () => b.page.all("mb-states")[0].children.map((row) => row.children[1].textContent);
  const control = (n: number) => b.page.all("mb-control")[n];
  assert.deepEqual(states(), ["On", "5", "F1 (hold)", "Option 1", "Pressed 0 times"]);

  control(0).fire("click");
  b.page.all("mb-canvas")[0].getBoundingClientRect = () => ({ left: 0, top: 0, width: 920, height: 1120 });
  control(1).fire("pointerdown", { button: 0, clientX: 280, clientY: 40 });
  assert.equal(states()[1], "5", "half way, on a canvas drawn at twice its size");
  dragging.get("pointermove")!({ clientX: 5000, clientY: 900 });
  assert.equal(states()[1], "10", "it follows the pointer off the canvas");
  dragging.get("pointerup")!({});
  assert.equal(dragging.size, 0);

  control(2).fire("click");
  assert.match(b.text("kind-keybind"), /press a key/);
  control(2).fire("keydown", pressed("Insert"));
  control(3).fire("click");
  assert.equal(b.page.all("mb-combo-option").length, 2);
  b.page.all("mb-combo-option")[1].fire("click");
  assert.equal(b.page.all("mb-combo-option").length, 0);
  control(4).fire("click");
  assert.deepEqual(states(), ["Off", "10", "INSERT (hold)", "Option 2", "Pressed 1 time"]);

  control(2).fire("click");
  const reset = b.button("Reset controls");
  control(2).fire("blur");
  assert.equal(b.button("Reset controls"), reset, "leaving a waiting keybind keeps the button being pressed");
  assert.doesNotMatch(b.text("kind-keybind"), /press a key/);
  reset.fire("click");
  assert.deepEqual(states(), ["On", "5", "F1 (hold)", "Option 1", "Pressed 0 times"]);
  control(0).fire("click");
  b.button("Exit preview").fire("click");
  assert.deepEqual(history(), before);
  assert.equal(b.page.all("mb-control").length, 0);
  b.button("Preview").fire("click");
  assert.equal(states()[0], "On", "each preview starts as the menu does");
  b.button("Save").fire("click");
  assert.deepEqual(b.asked("menu_template_save")[1].args.template, controls());
});

test("the inspector binds the next usable key as one undoable edit", async () => {
  const b = await builder([], controls());
  const select = () => b.page.all("mb-widget")[2].fire("pointerdown", { button: 0 });
  const listen = () => b.page.all("mb-listen")[0];
  select();
  listen().fire("click");
  assert.equal(listen().textContent, "Press a key\u2026");
  listen().fire("keydown", pressed("MetaLeft"));
  assert.match(b.text("mb-key-note"), /MetaLeft cannot be used/);
  listen().fire("keydown", pressed("Escape"));
  assert.equal(b.input("Default key").value, "F1");
  assert.equal(b.button("Undo").disabled, true, "nothing changed yet");

  listen().fire("click");
  listen().fire("keydown", pressed("Delete"));
  assert.equal(b.input("Default key").value, "DELETE");
  shortcut(pressed("Delete", { repeat: true, target: null, preventDefault() {} }));
  assert.equal(b.widgets().length, 5, "holding the key does not go on to delete the brick");
  b.button("Undo").fire("click");
  select();
  assert.equal(b.input("Default key").value, "F1");

  listen().fire("click");
  listen().fire("blur");
  listen().fire("keydown", pressed("KeyA"));
  assert.equal(b.input("Default key").value, "F1", "it stops waiting when the focus leaves");
});

test("a typed key gets its stored name, and an unknown one says so", async () => {
  const b = await builder([], controls());
  b.page.all("mb-widget")[2].fire("pointerdown", { button: 0 });
  b.input("Default key").type("page up");
  assert.equal(b.input("Default key").value, "PAGEUP");
  b.input("Default key").type("F99");
  assert.match(b.field("Default key").all("mb-field-note")[0].textContent, /`F99` is not a known key/);
  b.button("Undo").fire("click");
  b.button("Undo").fire("click");
  assert.equal(b.button("Undo").disabled, true);
});

test("the mode of a keybind is one undoable edit, and hold needs none", async () => {
  const b = await builder([], controls());
  const select = () => b.page.all("mb-widget")[2].fire("pointerdown", { button: 0 });
  const mode = () => b.field("Mode").querySelector("select")!;
  const choose = (value: string) => { mode().value = value; mode().fire("change"); };
  select();
  assert.equal(mode().value, "hold");
  choose("always");
  assert.match(b.text("kind-keybind"), /always/);
  choose("hold");
  answers.menu_template_save = ({ template }) => template;
  b.button("Undo").fire("click");
  b.button("Undo").fire("click");
  select();
  choose("toggle");
  b.button("Save").fire("click");
  await settled();
  assert.equal(b.asked("menu_template_save")[0].args.template.widgets[2].mode, "toggle");
  choose("hold");
  assert.ok(b.button("Save"));
  b.button("Save").fire("click");
  await settled();
  assert.deepEqual(b.asked("menu_template_save")[1].args.template, controls());
});

const problem = (severity: string, field: string, message: string, widget: string | null = "slider-1") =>
  ({ severity, widget, field, message });

test("Check build saves edits first, keeps the undo history, and shows what was found", async () => {
  const b = await builder();
  b.rename("Mine");
  b.button("Check build").fire("click");
  assert.equal(b.button("Checking\u2026").disabled, true);
  assert.equal(b.asked("menu_template_check").length, 0, "the edit is not on disk yet");
  const [save] = b.asked("menu_template_save");
  assert.equal(save.args.template.name, "Mine");
  save.settle(save.args.template);
  await settled();
  const [check] = b.asked("menu_template_check");
  assert.deepEqual(check.args, { id: "default" });
  check.settle({ diagnostics: [
    problem("error", "max", "the sysroot dislikes this range"),
    problem("warning", "name", "an odd name", null),
  ] });
  await settled();

  assert.equal(b.text("mb-status"), "1 problem to fix");
  assert.deepEqual(b.page.all("mb-problem").map((p) => p.textContent), ["the sysroot dislikes this range", "an odd name"]);
  assert.ok(b.page.all("mb-widget")[0].classList.contains("has-error"));
  assert.ok(b.page.all("mb-name")[0].classList.contains("has-warning"));
  b.page.all("mb-problem")[0].fire("click");
  assert.match(b.field("Max").all("mb-field-note")[0].textContent, /dislikes this range/);

  assert.equal(b.asked("menu_template_save").length, 1, "nothing is saved again");
  assert.equal(b.page.all("mb-name")[0].value, "Mine");
  b.button("Undo").fire("click");
  assert.equal(b.page.all("mb-name")[0].value, "Default menu", "the edit can still be undone");
  assert.equal(b.page.all("mb-problem").length, 0, "the findings were about the menu before the undo");
});

test("a saved menu is checked without saving it again, and a clean one is ready", async () => {
  const b = await builder();
  answers.menu_template_check = () => ({ diagnostics: [] });
  b.button("Check build").fire("click");
  await settled();
  assert.equal(b.asked("menu_template_save").length, 0);
  assert.equal(b.text("mb-status"), "Ready to build");
  assert.equal(b.button("Check build").disabled, false);

  answers.menu_template_check = () => ({ diagnostics: [problem("warning", "step", "a wide step")] });
  b.button("Preview").fire("click");
  b.button("Check build").fire("click");
  await settled();
  assert.equal(b.text("mb-status"), "Ready to build, with 1 warning");
  assert.equal(b.page.all("mb-control").length, 0, "the preview gives way to the markers");
  assert.ok(b.page.all("mb-widget")[0].classList.contains("has-warning"));
  assert.equal(b.button("Undo").disabled, true);
});

test("a problem the builder already shows is not listed twice", async () => {
  const wide = menu("default", "Default menu");
  wide.widgets[0].step = 20;
  const b = await builder([], wide);
  const shown = b.text("mb-problem");
  answers.menu_template_check = () => ({ diagnostics: [problem("warning", "step", shown)] });
  b.button("Check build").fire("click");
  await settled();
  assert.deepEqual(b.page.all("mb-problem").map((p) => p.textContent), [shown]);
});

test("a menu that cannot be saved is not checked", async () => {
  const b = await builder();
  b.select();
  b.input("Max").type("0");
  b.button("Check build").fire("click");
  await settled();
  assert.equal(b.asked("menu_template_save").length, 0);
  assert.equal(b.asked("menu_template_check").length, 0);
  assert.equal(b.text("mb-status"), "Not saved: 1 problem to fix");
  assert.equal(b.button("Check build").disabled, false);
});

test("a menu edited while it is saved for a check stays unsaved and is not checked", async () => {
  const b = await builder();
  b.rename("First");
  b.button("Check build").fire("click");
  b.rename("Second");
  const [save] = b.asked("menu_template_save");
  save.settle(save.args.template);
  await settled();
  assert.equal(b.asked("menu_template_check").length, 0);
  assert.equal(b.page.all("mb-name")[0].value, "Second");
  assert.match(b.text("mb-status"), /^Unsaved/);
});

test("a check that ends after an edit or a switch shows nothing", async () => {
  const late = { diagnostics: [problem("error", "max", "too late")] };
  for (const change of [
    (b: Awaited<ReturnType<typeof builder>>) => b.rename("Newer"),
    (b: Awaited<ReturnType<typeof builder>>) => b.open("Other"),
    (b: Awaited<ReturnType<typeof builder>>) => b.leave.forEach((fn) => fn()),
  ]) {
    const b = await builder();
    b.button("Check build").fire("click");
    await settled();
    change(b);
    const before = [b.text("mb-name"), b.text("mb-status"), b.text("mb-template")];
    b.asked("menu_template_check")[0].settle(late);
    await settled();
    assert.equal(b.page.all("mb-problem").length, 0);
    assert.deepEqual([b.text("mb-name"), b.text("mb-status"), b.text("mb-template")], before);
  }
});

test("a check that cannot run says why and changes nothing", async () => {
  const b = await builder();
  answers.menu_template_check = () => Promise.reject("makingrest-wb was not found");
  b.button("Check build").fire("click");
  await settled();
  assert.equal(b.text("mb-status"), "Not checked: makingrest-wb was not found");
  assert.equal(b.page.all("mb-problem").length, 0);
  assert.deepEqual([b.button("Check build").disabled, b.button("Undo").disabled], [false, true]);
});

test("a bind name is checked as it is typed, undone as one edit, and saved", async () => {
  const b = await builder([], controls());
  const select = (n: number) => b.page.all("mb-widget")[n].fire("pointerdown", { button: 0 });
  const note = () => b.field("Bind name").all("mb-field-note")[0].textContent;
  select(0);
  b.input("Bind name").type("class", false);
  assert.match(note(), /`class` is reserved/);
  assert.ok(b.field("Bind name").classList.contains("has-error"));
  b.input("Bind name").type("Aim Key", false);
  assert.match(note(), /lowercase letters/);
  b.input("Bind name").type("aim");
  assert.equal(note(), "");

  select(1);
  b.input("Bind name").type("aim");
  assert.equal(note(), "duplicate bind name `aim`");
  b.button("Save").fire("click");
  await settled();
  assert.equal(b.asked("menu_template_save").length, 0);
  b.button("Undo").fire("click");
  select(1);
  assert.equal(b.input("Bind name").value, "");

  b.input("Bind name").type("speed");
  b.input("Bind name").type(" ");
  answers.menu_template_save = ({ template }) => template;
  b.button("Save").fire("click");
  await settled();
  const { widgets } = b.asked("menu_template_save")[0].args.template;
  assert.equal(widgets[0].bind, "aim");
  assert.ok(!("bind" in widgets[1]), "an emptied box takes the name away");
});

test("a button's action is one undoable edit, and None takes it away", async () => {
  const b = await builder([], controls());
  const select = () => b.page.all("mb-widget")[4].fire("pointerdown", { button: 0 });
  const action = () => b.field("Action").querySelector("select")!;
  const choose = (value: string) => { action().value = value; action().fire("change"); };
  select();
  assert.equal(action().value, "");
  for (const value of ["close", "reset", "save", "load"]) {
    choose(value);
    assert.equal(action().value, value);
    assert.equal(b.page.all("mb-problem").length, 0);
  }
  b.button("Undo").fire("click");
  select();
  assert.equal(action().value, "save");
  answers.menu_template_save = ({ template }) => template;
  b.button("Save").fire("click");
  await settled();
  assert.equal(b.asked("menu_template_save")[0].args.template.widgets[4].action, "save");
  choose("");
  b.button("Save").fire("click");
  await settled();
  assert.deepEqual(b.asked("menu_template_save")[1].args.template, controls());
});

test("a duplicated brick has no bind name, so the menu can still be saved", async () => {
  const bound = controls();
  bound.widgets[0].bind = "aim";
  const b = await builder([], bound);
  b.page.all("mb-widget")[0].fire("pointerdown", { button: 0 });
  shortcut({ key: "d", code: "KeyD", ctrlKey: true, target: null, preventDefault() {} });
  await settled();
  answers.menu_template_save = ({ template }) => template;
  b.button("Save").fire("click");
  await settled();
  const { widgets } = b.asked("menu_template_save")[0].args.template;
  assert.deepEqual([widgets.length, widgets.map((w: MenuTemplate["widgets"][number]) => w.bind).filter(Boolean)], [6, ["aim"]]);
});

test("only bricks with a value offer a bind name, but a misplaced one can be taken away", async () => {
  const template = blankTemplate("default", "Default menu");
  addWidget(template, "label", { x: 0, y: 0, w: 100, h: 28 });
  Object.assign(addWidget(template, "panel", { x: 0, y: 40, w: 100, h: 28 }), { bind: "card", action: "close", mode: "hold" });
  const b = await builder([], template);
  const select = (n: number) => b.page.all("mb-widget")[n].fire("pointerdown", { button: 0 });
  select(0);
  assert.deepEqual([b.field("Bind name"), b.field("Action"), b.field("Mode")], [undefined, undefined, undefined]);
  select(1);
  assert.equal(b.page.all("mb-problem").length, 3);
  b.input("Bind name").type("");
  for (const [name, value] of [["Action", ""], ["Mode", "hold"]]) {
    const list = b.field(name).querySelector("select")!;
    list.value = value;
    list.fire("change");
  }
  assert.equal(b.page.all("mb-problem").length, 0);
});
