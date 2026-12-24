import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { canonicalKey, captureKey, MAX_KEY_NAME, MENU_KEYS } from "./menu-keys.ts";
import { addWidget, blankTemplate, clone, type Diagnostic, MenuDocument, setKey, validateTemplate } from "./menu-model.ts";
import { MenuPreview } from "./menu-preview.ts";

const press = (code: string, key = code, more = {}) => ({ code, key, ...more });

function everyControl() {
  const template = blankTemplate("menu", "Menu");
  for (const kind of ["panel", "checkbox", "slider", "keybind", "combo", "button"] as const) {
    addWidget(template, kind, { x: 20, y: 20, w: 200, h: 36 });
  }
  return template;
}

test("using every control changes neither the template nor its history", () => {
  const doc = new MenuDocument();
  doc.open(everyControl());
  const before = clone(doc.template!);
  doc.template!.name = "Edited";
  doc.commit(before);
  doc.undo();
  const template = clone(doc.template);
  const history = [doc.dirty, doc.canUndo, doc.canRedo];
  const tag = doc.tag();

  const preview = new MenuPreview(doc.template!);
  preview.click("checkbox-1");
  preview.slide("slider-1", 7.4);
  preview.click("combo-1");
  preview.choose("combo-1", "Option 2");
  preview.click("button-1");
  preview.click("keybind-1");
  preview.press("keybind-1", press("KeyG", "g"));
  assert.deepEqual(preview.states().map((s) => s.text), ["Off", "7", "G (hold)", "Option 2", "Pressed 1 time"]);

  assert.deepEqual(doc.template, template);
  assert.deepEqual([doc.dirty, doc.canUndo, doc.canRedo], history);
  assert.ok(doc.isCurrent(tag), "the document was not touched at all");
  preview.reset();
  assert.deepEqual(preview.states().map((s) => s.text), ["On", "5", "F1 (hold)", "Option 1", "Pressed 0 times"]);
});

test("a combo opens, closes, and takes only its own options", () => {
  const preview = new MenuPreview(everyControl());
  preview.click("combo-1");
  assert.equal(preview.open, "combo-1");
  preview.choose("combo-1", "Nothing");
  assert.equal(preview.value("combo-1"), "Option 1");
  preview.click("combo-1");
  assert.equal(preview.open, null);
  preview.click("combo-1");
  preview.click("checkbox-1");
  assert.equal(preview.open, null, "another control closes it");
});

test("the keyboard works each control", () => {
  const preview = new MenuPreview(everyControl());
  const values = (id: string, ...keys: string[]) => keys.map((key) => {
    preview.press(id, press(key, key));
    return preview.value(id);
  });
  assert.deepEqual(values("checkbox-1", " ", "Enter"), [false, true]);
  assert.deepEqual(values("slider-1", "ArrowRight", "ArrowDown", "End", "ArrowUp", "Home"), [6, 5, 10, 10, 0]);
  assert.deepEqual(values("combo-1", "ArrowDown", "ArrowDown", "ArrowUp"), ["Option 2", "Option 2", "Option 1"]);
  assert.equal(preview.press("checkbox-1", press("KeyS", "s")), false, "other keys go on to the builder");
  assert.equal(preview.press("panel-1", press("Enter")), true);
  assert.equal(preview.value("panel-1"), null);
});

test("a keybind waits for a key it can use, and Escape keeps the old one", () => {
  const preview = new MenuPreview(everyControl());
  preview.press("keybind-1", press("Enter"));
  assert.equal(preview.listening, "keybind-1");
  preview.press("keybind-1", press("Enter", "Enter", { repeat: true }));
  assert.deepEqual([preview.listening, preview.message], ["keybind-1", ""], "the key that began it is still held");
  preview.press("keybind-1", press("MetaLeft", "Meta"));
  assert.match(preview.message, /Meta cannot be used/);
  assert.equal(preview.listening, "keybind-1");
  preview.press("keybind-1", press("Escape"));
  assert.deepEqual([preview.listening, preview.value("keybind-1")], [null, "F1"]);

  preview.click("keybind-1");
  preview.press("keybind-1", press("Delete"));
  assert.deepEqual([preview.listening, preview.value("keybind-1")], [null, "DELETE"]);
});

const shared = (name: string) =>
  JSON.parse(readFileSync(new URL(`../../../../fixtures/menu/${name}`, import.meta.url), "utf8"));

test("the key table agrees with the backend", () => {
  assert.deepEqual(MENU_KEYS, shared("names.json").keys);
});

test("keys and modes are checked as the backend does", () => {
  // The builder does not edit binds or actions; the backend checks those when it saves.
  const ours = ({ field }: Diagnostic) => ["key", "default", "mode"].includes(field);
  for (const { name, template, expect } of shared("keybind-diagnostics.json")) {
    const whole = { ...blankTemplate("case", "Case"), ...template };
    assert.deepEqual(validateTemplate(whole).filter(ours), expect.filter(ours), name);
  }
});

test("no key is in the table twice, and each is found by every spelling", () => {
  for (const list of [MENU_KEYS.map((k) => k.vk), MENU_KEYS.flatMap((k) => [k.name, ...k.aliases])]) {
    assert.equal(new Set(list).size, list.length);
  }
  for (const { name, aliases } of MENU_KEYS) {
    assert.ok(name.length <= MAX_KEY_NAME);
    for (const text of [name, name.toLowerCase(), ...aliases]) assert.equal(canonicalKey(text), name);
  }
});

test("a key that is unknown or too long is an error, and a leftover default a warning", () => {
  const template = everyControl();
  const keybind = template.widgets.find((w) => w.kind === "keybind")!;
  const found = (key: string, value?: string) => {
    Object.assign(keybind, { key, default: value });
    return validateTemplate(template).map((d) => [d.severity, d.field]);
  };
  assert.deepEqual(found("F99"), [["error", "key"]]);
  assert.deepEqual(found("K".repeat(40)), [["error", "key"]]);
  assert.deepEqual(found("ins", "INSERT"), []);
  assert.deepEqual(found("F2", "F1"), [["warning", "default"]]);
  setKey(keybind, "MOUSE4");
  keybind.mode = "toggle";
  assert.deepEqual(validateTemplate(template), []);
  template.widgets.find((w) => w.kind === "slider")!.mode = "hold";
  assert.deepEqual(validateTemplate(template).map((d) => d.field), ["mode"]);
});

test("a captured key follows the keyboard layout, and tells left from right", () => {
  const bound = (code: string, key: string, keyCode: number) => captureKey(press(code, key, { keyCode }));
  assert.deepEqual(bound("KeyQ", "a", 65), { kind: "bound", key: "A" }, "the A of a French keyboard");
  assert.deepEqual(bound("ShiftRight", "Shift", 16), { kind: "bound", key: "RSHIFT" });
  assert.deepEqual(bound("Numpad0", "Insert", 45), { kind: "bound", key: "INSERT" }, "without Num Lock");
  assert.deepEqual(bound("NumpadEnter", "Enter", 13), { kind: "bound", key: "ENTER" });
  assert.deepEqual(captureKey(press("Escape")), { kind: "cancelled" });
  assert.deepEqual(bound("ControlLeft", "Control", 17), { kind: "bound", key: "LCTRL" });
  assert.equal(captureKey(press("", "")).kind, "waiting");
  // Without a virtual key, as while an input method is composing, the physical key decides.
  for (const [code, name] of [["KeyG", "G"], ["Digit7", "7"], ["Numpad3", "NUMPAD3"], ["ArrowUp", "UP"], ["Backquote", "GRAVE"], ["Equal", "EQUALS"], ["NumpadAdd", "ADD"]]) {
    assert.deepEqual(captureKey(press(code, "Process", { keyCode: 229 })), { kind: "bound", key: name });
  }
});

test("a key typed by hand gets its stored name", () => {
  assert.deepEqual([" page up ", "ins", "left_shift", "f5", "F99", ""].map(canonicalKey),
    ["PAGEUP", "INSERT", "LSHIFT", "F5", null, null]);
});

test("a keybind starts with its key, not an older template's default", () => {
  const template = everyControl();
  const keybind = template.widgets.find((w) => w.kind === "keybind")!;
  Object.assign(keybind, { key: "page up", default: "F9" });
  assert.equal(new MenuPreview(template).value(keybind.id), "PAGEUP");
  setKey(keybind, "HOME");
  assert.ok(!("default" in keybind));
  assert.equal(new MenuPreview(template).value(keybind.id), "HOME");
});

test("a keybind that is always on takes no key", () => {
  const template = everyControl();
  template.widgets.find((w) => w.kind === "keybind")!.mode = "always";
  const preview = new MenuPreview(template);
  preview.click("keybind-1");
  assert.equal(preview.listening, null);
  assert.equal(preview.states()[2].text, "Always on");
});
