import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { canonicalKey, captureKey, MAX_KEY_NAME, MENU_KEYS } from "./menu-keys.ts";
import { addWidget, blankTemplate, clone, MenuDocument, setKey, validateTemplate } from "./menu-model.ts";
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

test("keys, modes, binds and actions are checked as the backend does", () => {
  for (const { name, template, expect } of shared("keybind-diagnostics.json")) {
    const whole = { ...blankTemplate("case", "Case"), ...template, schema: 2 };
    assert.deepEqual(validateTemplate(whole), expect, name);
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

// ----- schema 2 -----

const widgets = () => {
  const template = { ...blankTemplate("case", "Case"), ...shared("widgets.json") };
  assert.deepEqual(validateTemplate(template), []);
  return template;
};
const shownIn = (preview: MenuPreview, ids: string[]) => ids.filter((id) => preview.shown(id));

test("the preview shows one page at a time, and pages inside pages", () => {
  const preview = new MenuPreview(widgets());
  const some = ["save", "aim-group", "aim-on", "style", "game", "inner", "deep"];
  assert.deepEqual(shownIn(preview, some), ["save", "aim-group", "aim-on"]);
  preview.choose("pages", "Visuals");
  assert.deepEqual(shownIn(preview, some), ["save", "style"]);
  preview.press("pages", press("ArrowRight"));
  assert.deepEqual(shownIn(preview, some), ["save", "game", "inner", "deep"]);
  preview.choose("inner", "One");
  assert.ok(!preview.shown("deep"));
  preview.reset();
  assert.equal(preview.value("pages"), "Aim");
});

test("conditions follow controls and whether a game is attached, and hidden controls keep their value", () => {
  const preview = new MenuPreview(widgets());
  assert.deepEqual([preview.shown("bones"), preview.enabled("smoothing")], [false, false]);
  preview.slide("smoothing", 9);
  assert.equal(preview.value("smoothing"), 4.5, "a disabled one does not move");
  assert.match(preview.states().find((s) => s.id === "smoothing")!.text, /, disabled$/);
  preview.click("aim-on");
  preview.slide("bones", 8.4);
  assert.deepEqual([preview.shown("bones"), preview.enabled("smoothing"), preview.value("bones")], [true, true, 9]);
  preview.click("aim-on");
  assert.deepEqual([preview.shown("bones"), preview.value("bones")], [false, 9]);
  assert.match(preview.states().find((s) => s.id === "bones")!.text, /, hidden$/);

  preview.choose("pages", "Visuals");
  assert.ok(!preview.shown("box-color"));
  preview.choose("style", "Boxes");
  assert.ok(preview.shown("box-color") && preview.shown("ammo-range") && preview.enabled("loot-color"));
  preview.click("loot");
  preview.choose("loot", "Ammo");
  assert.deepEqual([preview.shown("ammo-range"), preview.enabled("loot-color"), preview.open], [false, false, "loot"]);

  preview.choose("pages", "Info");
  assert.deepEqual([shownIn(preview, ["players", "wait"]), preview.enabled("refresh")], [["wait"], false]);
  preview.setAttached(true);
  assert.deepEqual([shownIn(preview, ["players", "wait"]), preview.enabled("refresh")], [["players"], true]);
});

test("a multi-select switches options with its list open, by pointer and by key", () => {
  const preview = new MenuPreview(widgets());
  preview.choose("pages", "Visuals");
  preview.click("loot");
  preview.choose("loot", "Weapons");
  assert.deepEqual([preview.value("loot"), preview.open], [["Weapons", "Ammo"], "loot"], "in the order of the options");
  for (const key of ["ArrowDown", "Enter", "ArrowDown", "ArrowDown", " "]) preview.press("loot", press(key));
  assert.deepEqual([preview.value("loot"), preview.open], [["Weapons", 'Armor = "Heavy"'], "loot"]);
  assert.equal(preview.states().find((s) => s.id === "loot")!.text, "2 of 3");
  preview.press("loot", press("Escape"));
  assert.equal(preview.open, null);
  preview.click("box-color");
  assert.equal(preview.open, null, "a hidden picker does not open");
  preview.choose("style", "Boxes");
  preview.click("box-color");
  preview.pick("box-color", "#00FF00FF");
  assert.deepEqual([preview.value("box-color"), preview.open], ["#00FF00FF", "box-color"]);
});

test("what is open closes when its brick goes away", () => {
  const template = widgets();
  const keyed = template.widgets.find((w: { id: string }) => w.id === "style")!;
  Object.assign(keyed, { page: undefined, visible_when: { control: "aim-key" }, enabled_when: { attached: true } });
  const preview = new MenuPreview(template);
  assert.deepEqual(preview.switches(), [{ id: "aim-key", label: "Key", on: false }]);
  assert.ok(!preview.shown("style"));
  preview.setAttached(true);
  preview.setActive("aim-key", true);
  preview.click("style");
  assert.equal(preview.open, "style");
  preview.setActive("aim-key", false);
  assert.equal(preview.open, null);
  preview.setActive("aim-key", true);
  preview.click("style");
  preview.setAttached(false);
  assert.equal(preview.open, null);
  template.widgets.find((w: { id: string }) => w.id === "aim-key")!.mode = "always";
  const always = new MenuPreview(template);
  assert.deepEqual([always.shown("style"), always.switches()], [true, []]);
});

test("a menu whose pages go round in a circle can still be previewed", () => {
  const template = blankTemplate("menu", "Menu");
  for (const id of ["a", "b"]) Object.assign(addWidget(template, "tabs", { x: 0, y: 0, w: 200, h: 30 }), { id });
  template.widgets[0].page = { tabs: "b", name: "Page 1" };
  template.widgets[1].page = { tabs: "a", name: "Page 1" };
  template.widgets[1].visible_when = { control: "gone" };
  assert.equal(new MenuPreview(template).shown("a"), true);
});
