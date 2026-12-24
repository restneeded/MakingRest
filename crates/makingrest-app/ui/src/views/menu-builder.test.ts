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

test("the AI helper reads the default model each time it opens, and keeps what is typed", async () => {
  const b = await builder();
  assert.equal(b.asked("settings").length, 0, "not before it is opened");
  b.button("AI helper").fire("click");
  await settled();
  assert.equal(b.text("mb-ai-model-spec"), "test:model");
  b.page.all("mb-ai-input")[0].type("Add a slider", false);

  const reopen = () => { b.button("Inspector").fire("click"); b.button("AI helper").fire("click"); };
  reopen();
  const box = b.page.all("mb-ai-input")[0];
  assert.equal(box.value, "Add a slider");
  assert.ok(!box.disabled, "it can be typed in while the model is read again");
  await settled();
  assert.equal(b.page.all("mb-ai-input")[0], box, "the same model leaves the box alone");

  answers.settings = () => ({ default_model: "test:other", providers: [] });
  reopen();
  await settled();
  assert.equal(b.asked("settings").length, 3);
  assert.equal(b.text("mb-ai-model-spec"), "test:other");
  assert.equal(b.page.all("mb-ai-input")[0].value, "Add a slider");
});

test("without a default model the AI helper opens the page that sets one", async () => {
  const b = await builder();
  answers.settings = () => ({ default_model: null, providers: [] });
  b.button("AI helper").fire("click");
  await settled();
  const stored: string[][] = [];
  Object.assign(globalThis, { sessionStorage: { setItem: (...pair: string[]) => stored.push(pair) } });
  b.button("Open Settings").fire("click");
  assert.deepEqual(stored, [["settings-tab", "model"]]);
});

test("the inspector of the whole template has no empty hint", async () => {
  const b = await builder();
  const hints = b.page.all("mb-inspector-pane")[0].all("hint");
  assert.deepEqual(hints.filter((hint) => !hint.textContent), []);
  assert.equal(b.page.all("mb-inspector-note").length, 0);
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

/** A group with a checkbox and a slider in it, and a button outside, on a canvas shown at its size. */
function groupedMenu() {
  const template = blankTemplate("default", "Default menu");
  addWidget(template, "group", { x: 40, y: 40, w: 200, h: 120 });
  addWidget(template, "checkbox", { x: 56, y: 72, w: 120, h: 28 }).bind = "aim";
  addWidget(template, "slider", { x: 56, y: 112, w: 160, h: 36 });
  addWidget(template, "button", { x: 296, y: 400, w: 100, h: 32 });
  return template;
}
async function groupBuilder(template = groupedMenu()) {
  const b = await builder([], template);
  // Undo and switching templates build the canvas again.
  const canvas = () => Object.assign(b.page.all("mb-canvas")[0], {
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 460, height: 560 }),
  });
  const brick = (id: string) => b.page.all("mb-widget").find((w) => w.dataset.id === id)!;
  const press = (id: string, more = {}) => {
    canvas();
    brick(id).fire("pointerdown", { button: 0, clientX: 100, clientY: 100, ...more });
  };
  const move = (clientX: number, clientY: number) => dragging.get("pointermove")!({ clientX, clientY });
  const release = () => dragging.get("pointerup")!({});
  return {
    ...b, canvas, press, move, release,
    click: (id: string, more = {}) => { press(id, more); release(); },
    key: (key: string, more = {}) => shortcut({ key, code: key, target: null, preventDefault() {}, ...more }),
    place: (id: string) => /left:(.+?)px;top:(.+?)px/.exec(brick(id).css)!.slice(1).map(Number),
    selected: () => b.page.all("selected").map((w) => w.dataset.id),
    along: () => b.page.all("along").map((w) => w.dataset.id),
    history: () => [!b.button("Undo").disabled, !b.button("Redo").disabled],
    toasts: () => (document.body as unknown as FakeElement).all("toast").map((el) => el.textContent),
  };
}

test("dragging a group moves its contents with it, as one undoable edit", async () => {
  const b = await groupBuilder();
  b.press("group-1");
  assert.deepEqual([b.selected(), b.along()], [["group-1"], ["checkbox-1", "slider-1"]]);
  for (const x of [110, 130, 117]) b.move(x, 116);
  assert.deepEqual([b.place("group-1"), b.place("checkbox-1"), b.place("slider-1")], [[56, 56], [72, 88], [72, 128]]);
  b.release();
  assert.equal(dragging.size, 0);
  assert.deepEqual([b.place("checkbox-1"), b.place("button-1"), b.history()], [[72, 88], [296, 400], [true, false]]);
  b.button("Undo").fire("click");
  assert.deepEqual([b.place("group-1"), b.place("checkbox-1"), b.history()], [[40, 40], [56, 72], [false, true]]);
  b.button("Redo").fire("click");
  assert.deepEqual(b.place("slider-1"), [72, 128]);
});

test("a drag that is cancelled or ends where it began leaves nothing to undo", async () => {
  const b = await groupBuilder();
  const status = b.text("mb-status");
  b.press("group-1");
  b.move(200, 200);
  b.key("d", { ctrlKey: true });
  assert.equal(b.widgets().length, 4, "nothing else is edited in the middle of a drag");
  b.key("Escape");
  assert.deepEqual([b.place("checkbox-1"), b.history(), b.text("mb-status")], [[56, 72], [false, false], status]);
  b.press("group-1");
  b.move(200, 200);
  b.move(101, 101);
  b.release();
  assert.deepEqual([b.place("checkbox-1"), b.history(), b.text("mb-status")], [[56, 72], [false, false], status]);
});

test("a group is nudged, placed, duplicated, and deleted with its contents, one undo each", async () => {
  const b = await groupBuilder();
  const start = b.widgets();
  b.click("group-1");
  b.key("ArrowRight");
  assert.deepEqual([b.place("group-1"), b.place("slider-1")], [[41, 40], [57, 112]]);
  b.input("X").type("100");
  assert.deepEqual([b.place("group-1"), b.place("slider-1")], [[100, 40], [116, 112]]);
  b.button("Undo").fire("click");
  b.button("Undo").fire("click");
  assert.deepEqual([b.place("slider-1"), b.history()[0]], [[56, 112], false]);

  b.key("d", { ctrlKey: true });
  assert.deepEqual([b.selected(), b.along()], [["group-copy-1"], ["checkbox-copy-1", "slider-copy-1"]]);
  assert.deepEqual(b.place("checkbox-copy-1"), [72, 88]);
  b.button("Undo").fire("click");
  assert.deepEqual([b.widgets(), b.history()[0]], [start, false]);

  b.click("group-1");
  b.key("Delete");
  assert.deepEqual(b.widgets(), ["button-1"]);
  b.button("Undo").fire("click");
  assert.deepEqual([b.widgets(), b.history()[0]], [start, false]);
});

test("Shift-click takes bricks in and out of the selection, which moves as one block", async () => {
  const b = await groupBuilder();
  b.click("checkbox-1");
  assert.equal(b.page.all("mb-handle").length, 8);
  b.click("button-1", { shiftKey: true });
  assert.deepEqual(b.selected(), ["checkbox-1", "button-1"]);
  assert.equal(b.page.all("mb-handle").length, 0);
  assert.match(b.text("mb-inspector-kind"), /^2 bricks$/);
  b.press("button-1");
  b.move(5000, 108);
  b.move(400, 108);
  b.release();
  assert.deepEqual([b.place("checkbox-1"), b.place("button-1")], [[120, 80], [360, 408]], "as far as the button goes");
  assert.deepEqual(b.selected(), ["checkbox-1", "button-1"]);
  b.button("Undo").fire("click");
  assert.deepEqual([b.place("checkbox-1"), b.place("button-1"), b.history()[0]], [[56, 72], [296, 400], false]);
  b.click("checkbox-1", { shiftKey: true });
  assert.deepEqual(b.selected(), ["button-1"]);
  b.click("checkbox-1", { shiftKey: true });
  b.click("checkbox-1");
  assert.deepEqual(b.selected(), ["checkbox-1"], "a click without Shift picks one of them");
  assert.equal(b.history()[0], false);
});

test("a box drawn on the canvas selects, Shift adds to it, and Escape gives the selection back", async () => {
  const b = await groupBuilder();
  const canvas = b.canvas();
  const draw = (from: number[], to: number[], more = {}) => {
    canvas.fire("pointerdown", { button: 0, clientX: from[0], clientY: from[1], ...more });
    b.move(to[0], to[1]);
  };
  draw([250, 300], [50, 65]);
  assert.equal(b.page.all("mb-marquee").length, 1);
  b.release();
  assert.equal(b.page.all("mb-marquee").length, 0);
  assert.deepEqual(b.selected(), ["checkbox-1", "slider-1"]);
  draw([280, 380], [450, 900], { shiftKey: true });
  b.release();
  assert.deepEqual(b.selected(), ["checkbox-1", "slider-1", "button-1"]);
  draw([10, 10], [20, 20]);
  b.key("Escape");
  assert.deepEqual([b.selected().length, dragging.size], [3, 0]);
  b.press("group-1", { shiftKey: true });
  b.move(110, 90);
  b.release();
  assert.deepEqual(b.selected().length, 3, "with Shift a box can start on a brick");
  draw([5, 5], [450, 550]);
  b.release();
  assert.deepEqual(b.selected(), ["group-1", "button-1"]);
  canvas.fire("pointerdown", { button: 0, clientX: 5, clientY: 5 });
  b.release();
  assert.deepEqual([b.selected(), b.history()[0]], [[], false]);
});

test("the inspector lines bricks up and spaces them out, one undo each", async () => {
  const b = await groupBuilder();
  b.click("checkbox-1");
  b.click("slider-1", { shiftKey: true });
  assert.equal(b.button("Across").disabled, true, "two bricks have one gap");
  b.click("button-1", { shiftKey: true });
  b.button("Right").fire("click");
  assert.deepEqual([b.place("checkbox-1"), b.place("slider-1"), b.place("button-1")], [[276, 72], [236, 112], [296, 400]]);
  b.button("Undo").fire("click");
  assert.deepEqual([b.place("checkbox-1"), b.history()[0]], [[56, 72], false]);
  assert.equal(b.selected().length, 3, "undo keeps the selection");
  b.button("Down").fire("click");
  assert.deepEqual([b.place("checkbox-1"), b.place("slider-1"), b.place("button-1")], [[56, 72], [56, 232], [296, 400]]);
  b.button("Down").fire("click");
  b.button("Undo").fire("click");
  assert.deepEqual([b.place("slider-1"), b.history()[0]], [[56, 112], false], "a second time changed nothing");

  b.click("group-1");
  b.click("checkbox-1", { shiftKey: true });
  assert.equal(b.button("Left").disabled, true, "a group and what is in it are one block");
});

test("bricks are pasted into another template, with taken bind names changed, in one undo", async () => {
  const b = await groupBuilder();
  b.key("c", { ctrlKey: true });
  b.click("group-1");
  b.key("c", { ctrlKey: true });
  assert.match(b.toasts().at(-1)!, /^Copied 3 bricks$/);
  b.open("Other");
  b.key("v", { ctrlKey: true });
  assert.deepEqual(b.widgets(), ["slider-1", "group-1", "checkbox-1", "slider-2"]);
  assert.deepEqual([b.selected(), b.along()], [["group-1"], ["checkbox-1", "slider-2"]]);
  assert.deepEqual([b.place("group-1"), b.place("checkbox-1")], [[40, 40], [56, 72]]);

  b.button("Paste").fire("click");
  assert.match(b.toasts().at(-1)!, /aim to aim_2$/);
  assert.equal(b.page.all("mb-problem").length, 0);
  b.button("Undo").fire("click");
  assert.equal(b.widgets().length, 4);
  b.button("Undo").fire("click");
  assert.deepEqual([b.widgets(), b.history()[0]], [["slider-1"], false]);
  b.button("Redo").fire("click");
  answers.menu_template_save = ({ template }) => template;
  b.button("Save").fire("click");
  await settled();
  const { id, widgets } = b.asked("menu_template_save")[0].args.template;
  assert.equal(id, "other");
  assert.deepEqual(widgets.map((w: MenuTemplate["widgets"][number]) => [w.group, w.bind]),
    [[undefined, undefined], [undefined, undefined], ["group-1", "aim"], ["group-1", undefined]]);
});

test("grouped edits make an AI reply and a build check stale, and selecting does not", async () => {
  const b = await groupBuilder();
  const reply = await b.ask();
  b.press("group-1");
  b.move(120, 120);
  await reply();
  assert.match(b.text("waiting"), /was edited after you asked/);
  b.release();
  assert.deepEqual([b.widgets().length, b.place("checkbox-1")], [4, [80, 96]]);

  const c = await groupBuilder();
  c.click("checkbox-1", { shiftKey: true });
  const next = await c.ask();
  c.click("button-1", { shiftKey: true });
  await next();
  assert.deepEqual(c.widgets(), ["label-1"]);

  answers.menu_template_check = () => ({ diagnostics: [problem("warning", "label", "an odd label", "label-1")] });
  answers.menu_template_save = ({ template }) => template;
  c.button("Check build").fire("click");
  await settled();
  assert.equal(c.page.all("mb-problem").length, 1);
  c.click("label-1");
  assert.equal(c.page.all("mb-problem").length, 1);
  c.key("ArrowRight");
  assert.equal(c.page.all("mb-problem").length, 0);
});

test("copy, paste, and delete leave the menu alone during a preview", async () => {
  const b = await groupBuilder();
  b.click("group-1");
  b.button("Copy").fire("click");
  b.button("Preview").fire("click");
  assert.equal(b.button("Paste").disabled, true);
  for (const key of ["v", "d"]) b.key(key, { ctrlKey: true });
  b.key("Delete");
  assert.deepEqual([b.widgets().length, b.history()[0]], [4, false]);
});

// ----- pages and conditions -----

/** The grouped menu with tabs, the group being on their first page. */
async function pagedBuilder(more: Record<string, object> = {}) {
  const template = blankTemplate("default", "Default menu");
  addWidget(template, "tabs", { x: 0, y: 0, w: 200, h: 30 });
  addWidget(template, "group", { x: 40, y: 40, w: 200, h: 120 });
  addWidget(template, "checkbox", { x: 56, y: 72, w: 120, h: 28 });
  addWidget(template, "slider", { x: 56, y: 112, w: 160, h: 36 });
  addWidget(template, "button", { x: 296, y: 400, w: 100, h: 32 });
  for (const w of template.widgets.slice(1, 4)) w.page = { tabs: "tabs-1", name: "Page 1" };
  for (const w of template.widgets) Object.assign(w, more[w.id]);
  const b = await groupBuilder(template);
  const list = (name: string, n = 0) => b.field(name).querySelectorAll("select")[n];
  return {
    ...b, list,
    choose: (name: string, value: string, n = 0) => { const el = list(name, n); el.value = value; el.fire("change"); },
    saved: async () => {
      answers.menu_template_save = ({ template }) => template;
      b.button("Save").fire("click");
      await settled();
      const widgets: MenuTemplate["widgets"] = b.asked("menu_template_save").at(-1)!.args.template.widgets;
      return (id: string) => widgets.find((w) => w.id === id)!;
    },
  };
}
const PAGE_1 = JSON.stringify(["tabs-1", "Page 1"]);
const PAGE_2 = JSON.stringify(["tabs-1", "Page 2"]);

test("a click on a page's name shows that page, which is no edit", async () => {
  const b = await pagedBuilder();
  b.click("tabs-1", { clientX: 150, clientY: 10 });
  assert.deepEqual([b.widgets(), b.selected(), b.history()[0]], [["tabs-1", "button-1"], ["tabs-1"], false]);
  assert.equal(b.page.all("mb-tab-line").length, 1);
  b.input("Id").type("pages");
  assert.deepEqual([b.widgets(), b.selected()], [["pages", "button-1"], ["pages"]], "the page stays open under the new id");
  b.button("Undo").fire("click");
  b.click("tabs-1", { clientX: 50, clientY: 10 });
  assert.equal(b.widgets().length, 5);
});

test("a group goes to another page with its contents, and undo brings it back into view", async () => {
  const b = await pagedBuilder();
  b.click("group-1");
  assert.equal(b.list("Page").value, PAGE_1);
  b.choose("Page", PAGE_2);
  assert.deepEqual([b.widgets().length, b.list("Page").value, b.history()[0]], [5, PAGE_2, true], "the canvas turns to it");
  const saved = await b.saved();
  assert.deepEqual(["group-1", "checkbox-1", "slider-1"].map((id) => saved(id).page?.name), ["Page 2", "Page 2", "Page 2"]);
  b.click("button-1");
  b.choose("Page", PAGE_2);
  b.button("Undo").fire("click");
  assert.equal(b.list("Page").value, "");
});

test("a condition is picked by control and value, each one undoable edit", async () => {
  const b = await pagedBuilder();
  b.click("slider-1");
  b.choose("Shown when", "control:tabs-1");
  assert.deepEqual([b.list("Shown when").value, b.list("Shown when", 1).value], ["control:tabs-1", "is:Page 1"]);
  b.choose("Enabled when", "control:checkbox-1");
  b.choose("Enabled when", "false", 1);
  const saved = await b.saved();
  assert.deepEqual([saved("slider-1").visible_when, saved("slider-1").enabled_when],
    [{ control: "tabs-1", is: "Page 1" }, { control: "checkbox-1", is: false }]);
  b.choose("Shown when", "attached:false");
  assert.equal(b.field("Shown when").querySelectorAll("select").length, 1);
  b.button("Undo").fire("click");
  assert.equal(b.list("Shown when").value, "control:tabs-1");
  assert.equal(b.page.all("mb-problem").length, 0);
});

test("a broken condition is marked and can be taken away, and a wrong id is refused", async () => {
  const b = await pagedBuilder({ "button-1": { enabled_when: { control: "gone" } }, "group-1": { enabled_when: { attached: true } } });
  assert.equal(b.page.all("mb-problem").length, 2);
  b.click("button-1");
  assert.equal(b.list("Enabled when").value, "broken");
  assert.ok(b.field("Enabled when").classList.contains("has-error"));
  b.choose("Enabled when", "");
  b.click("group-1");
  b.choose("Contents enabled when", "attached:false");
  b.choose("Contents enabled when", "");
  assert.equal(b.page.all("mb-problem").length, 0);
  b.input("Id").type("button-1");
  assert.match(b.toasts().at(-1)!, /already has the id button-1/);
  assert.equal(b.input("Id").value, "group-1");
});

test("a page that gets another name keeps its bricks and stays open", async () => {
  const b = await pagedBuilder();
  b.click("tabs-1", { clientX: 150, clientY: 10 });
  const names = b.field("Pages (one per line)").querySelector("textarea")!;
  names.type("Aim\nVisuals");
  assert.equal(b.field("Page on the canvas").querySelector("select")!.value, "Visuals");
  const saved = await b.saved();
  assert.deepEqual([saved("slider-1").page, saved("tabs-1").default], [{ tabs: "tabs-1", name: "Aim" }, "Aim"]);
});

test("the preview turns pages, follows conditions, and has a game attached on request", async () => {
  const b = await pagedBuilder({
    "slider-1": { enabled_when: { control: "checkbox-1" } }, "button-1": { visible_when: { attached: true } },
  });
  const control = (id: string) => b.page.all("mb-widget").find((w) => w.dataset.id === id)!.all("mb-control");
  b.button("Preview").fire("click");
  assert.deepEqual(b.widgets(), ["tabs-1", "group-1", "checkbox-1", "slider-1"]);
  control("checkbox-1")[0].fire("click");
  assert.deepEqual([control("slider-1").length, b.page.all("off").map((w) => w.dataset.id)], [0, ["slider-1"]]);
  const box = b.page.all("mb-simulate")[0].querySelector("input")! as FakeElement & { checked: boolean };
  box.checked = true;
  box.fire("change");
  assert.ok(b.widgets().includes("button-1"));
  control("tabs-1")[1].fire("click");
  assert.deepEqual(b.widgets(), ["tabs-1", "button-1"]);
  b.button("Exit preview").fire("click");
  assert.deepEqual([b.widgets().length, b.history()[0]], [5, false]);
});

test("bricks of the new kinds are added, set up, and previewed", async () => {
  const b = await builder([], blankTemplate("default", "Default menu"));
  const brick = (name: string) => b.page.all("mb-brick").find((el) => el.all("mb-brick-name")[0].textContent === name)!;
  for (const name of ["Whole number", "Multi-select", "Colour", "Status"]) brick(name).fire("click");
  assert.deepEqual(b.widgets(), ["int-slider-1", "multi-select-1", "color-picker-1", "status-1"]);
  const select = (n: number) => b.page.all("mb-widget")[n].fire("pointerdown", { button: 0 });
  select(0);
  b.input("Step").type("1.5");
  assert.match(b.text("mb-problem"), /step must be a whole number/);
  b.input("Step").type("2");
  select(1);
  b.field("On at the start").querySelectorAll("input")[1].fire("change");
  assert.match(b.page.all("mb-widget")[1].textContent, /2 of 3/);
  select(2);
  b.field("Starting colour").querySelectorAll("input")[1].type("#00FF0080");
  select(3);
  b.input("Starting text").type("3 players");
  assert.match(b.page.all("mb-widget")[3].textContent, /3 players/);
  assert.equal(b.page.all("mb-problem").length, 0);

  b.button("Preview").fire("click");
  const control = (n: number) => b.page.all("mb-widget")[n].all("mb-control")[0];
  control(1).fire("click");
  b.page.all("mb-combo-option")[2].fire("click");
  assert.equal(b.page.all("mb-combo-option").length, 3, "the list stays open");
  assert.match(b.page.all("mb-widget")[1].textContent, /All/);
  control(2).fire("click");
  const [swatch, alpha] = b.page.all("mb-picker")[0].querySelectorAll("input");
  swatch.value = "#112233";
  alpha.value = "255";
  alpha.fire("input");
  assert.equal(b.page.all("mb-picker")[0].children[0], swatch, "the picker is not drawn again under the pointer");
  assert.match(b.text("mb-states"), /#112233FF/);
});
