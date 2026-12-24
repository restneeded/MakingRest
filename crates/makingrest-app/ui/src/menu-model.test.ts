import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import type { MenuTemplate, MenuWidget } from "./api";
import {
  addWidget, blankTemplate, clone, type Diagnostic, duplicateWidget, errorsIn, marker, MenuDocument, problemsAt,
  resizeCanvas, setOptions, setSliderValue, sliderValue, slugify, uniqueTemplateId, uniqueTemplateName, validateTemplate,
} from "./menu-model.ts";
import { isBind, isReservedBind, RESERVED_BINDS, RESERVED_NUMBERED_BINDS } from "./menu-binds.ts";

// Also run by makingrest-wbcore, which has the last word when a template is saved.
const cases: { name: string; template: MenuTemplate; expect: Diagnostic[] }[] =
  JSON.parse(readFileSync(new URL("../../../../fixtures/menu/diagnostics.json", import.meta.url), "utf8"));

const rect = { x: 20, y: 20, w: 200, h: 36 };
function withSlider(): { template: MenuTemplate; slider: MenuWidget } {
  const template = blankTemplate("menu", "Menu");
  return { template, slider: addWidget(template, "slider", rect) };
}

for (const { name, template, expect } of cases) {
  test(`validation agrees with the backend: ${name}`, () => {
    assert.deepEqual(validateTemplate(template), expect);
  });
}

test("every new brick is valid", () => {
  const template = blankTemplate("menu", "Menu");
  for (const kind of ["label", "checkbox", "slider", "keybind", "combo", "button", "separator", "group", "panel"] as const) {
    addWidget(template, kind, rect);
    addWidget(template, kind, rect);
  }
  assert.deepEqual(validateTemplate(template), []);
  assert.deepEqual(template.widgets.slice(0, 2).map((w) => w.id), ["label-1", "label-2"]);
});

test("a slider range is checked while it is typed, and marks only its own field", () => {
  const { template, slider } = withSlider();
  addWidget(template, "label", rect);
  setSliderValue(slider, "max", "0");
  const found = validateTemplate(template);
  assert.equal(marker(problemsAt(found, slider.id, "max"))?.severity, "error");
  assert.equal(marker(problemsAt(found, slider.id, "min")), null);
  assert.equal(marker(problemsAt(found, "label-1")), null);
  assert.equal(marker(problemsAt(found, null)), null);

  setSliderValue(slider, "max", "10");
  setSliderValue(slider, "step", "20");
  const coarse = validateTemplate(template);
  assert.equal(marker(problemsAt(coarse, slider.id))?.severity, "warning");
  assert.deepEqual(errorsIn(coarse), [], "a warning does not block saving");
});

test("a cleared slider value goes back to the unset one", () => {
  const { template, slider } = withSlider();
  for (const field of ["min", "max", "step", "default"] as const) setSliderValue(slider, field, " ");
  assert.deepEqual((["min", "max", "step", "default"] as const).map((f) => sliderValue(slider, f)), [0, 100, 1, 0]);
  assert.ok(!("max" in slider));
  assert.deepEqual(validateTemplate(template), []);
});

test("combo options keep the default on one of them", () => {
  const template = blankTemplate("menu", "Menu");
  const combo = addWidget(template, "combo", rect);
  setOptions(combo, " Hold \r\n\r\nToggle");
  assert.deepEqual([combo.options, combo.default], [["Hold", "Toggle"], "Hold"]);
  setOptions(combo, "\n");
  assert.deepEqual([combo.options, combo.default], [["Option 1"], "Option 1"]);
});

test("a copied brick gets its own id and stays on the canvas, as all do when it shrinks", () => {
  const { template, slider } = withSlider();
  slider.x = 260;
  const copy = duplicateWidget(template, slider);
  assert.deepEqual([copy.id, copy.x, copy.y], ["slider-copy-1", 260, 36]);
  assert.equal(resizeCanvas(template, "width", 460), false);
  assert.equal(resizeCanvas(template, "width", 50), true);
  assert.equal(template.canvas.width, 160);
  assert.deepEqual(validateTemplate(template), []);
});

test("reserved bind names agree with the backend", () => {
  const names = JSON.parse(readFileSync(new URL("../../../../fixtures/menu/names.json", import.meta.url), "utf8"));
  assert.deepEqual([RESERVED_BINDS, RESERVED_NUMBERED_BINDS], [names.reserved, names.reserved_numbered]);
  for (const name of ["class", "xor_eq", "near", "rad1", "stc32", "w_aim", "consume_fire", "fire_pressed"]) {
    assert.ok(isBind(name) && isReservedBind(name), name);
  }
  for (const name of ["aim_speed", "classes", "near_plane", "rad", "x1", "a".repeat(64)]) {
    assert.ok(isBind(name) && !isReservedBind(name), name);
  }
  for (const name of ["", "Aim", "1st", "_aim", "aim_", "aim__key", "aim-key", "aim key", "a".repeat(65)]) {
    assert.ok(!isBind(name), name);
  }
});

test("a copy leaves the bind name to the original and keeps the rest", () => {
  const template = blankTemplate("menu", "Menu");
  const button = addWidget(template, "button", rect);
  Object.assign(button, { bind: "reset_all", action: "reset" });
  const copy = duplicateWidget(template, button);
  assert.ok(!("bind" in copy));
  assert.deepEqual([copy.action, button.bind], ["reset", "reset_all"]);
  duplicateWidget(template, copy);
  assert.deepEqual(validateTemplate(template), []);
});

test("new ids avoid every taken file name, in any case", () => {
  assert.equal(slugify("  My Menu! "), "my-menu");
  assert.equal(uniqueTemplateId("My menu", ["My-Menu", "my-menu-2"]), "my-menu-3");
  assert.equal(uniqueTemplateName("Untitled menu", ["untitled MENU"]), "Untitled menu 2");
});

test("undo and redo restore whole edits", () => {
  const doc = new MenuDocument();
  assert.equal(doc.undo(), false);
  doc.open(blankTemplate("menu", "Menu"));
  const before = clone(doc.template!);
  addWidget(doc.template!, "label", rect);
  doc.commit(before);
  assert.deepEqual([doc.dirty, doc.canUndo, doc.canRedo], [true, true, false]);
  assert.equal(doc.undo(), true);
  assert.deepEqual([doc.template!.widgets.length, doc.canUndo, doc.canRedo], [0, false, true]);
  doc.redo();
  assert.equal(doc.template!.widgets.length, 1);
  doc.open(blankTemplate("other", "Other"));
  assert.deepEqual([doc.dirty, doc.canUndo, doc.canRedo], [false, false, false]);
});

test("a tag goes stale with any edit, undo, or switch, even back to the same template", () => {
  const menu = blankTemplate("menu", "Menu");
  const doc = new MenuDocument();
  assert.equal(doc.isCurrent(doc.tag()), false, "nothing is open");
  doc.open(menu);
  const stale = (change: () => void) => {
    const tag = doc.tag();
    assert.equal(doc.isCurrent(tag), true);
    change();
    return !doc.isCurrent(tag);
  };
  assert.ok(stale(() => doc.touch()));
  assert.ok(stale(() => doc.commit(clone(menu))));
  assert.ok(stale(() => doc.undo()));
  assert.ok(stale(() => doc.redo()));
  assert.ok(stale(() => { doc.open(blankTemplate("other", "Other")); doc.open(menu); }));
  assert.ok(stale(() => doc.open(null)));
});

test("a save does not replace edits made while it ran", () => {
  const doc = new MenuDocument();
  doc.open(blankTemplate("menu", " Menu "), true);
  const stored = { ...clone(doc.template!), name: "Menu" };
  const late = doc.tag()!;
  doc.template!.name = "Newer";
  doc.touch();
  assert.equal(doc.saved(stored, late), false);
  assert.deepEqual([doc.template!.name, doc.dirty], ["Newer", true]);
  assert.equal(doc.saved(stored, doc.tag()!), true);
  assert.deepEqual([doc.template!.name, doc.dirty], ["Menu", false]);
});

test("a save on the way to something else keeps the undo history", () => {
  const doc = new MenuDocument();
  doc.open(blankTemplate("menu", "Menu"));
  const before = clone(doc.template!);
  doc.template!.name = "Renamed";
  doc.commit(before);
  assert.equal(doc.saved(clone(doc.template!), doc.tag()!, true), true);
  assert.deepEqual([doc.dirty, doc.canUndo], [false, true]);
  doc.undo();
  assert.deepEqual([doc.template!.name, doc.dirty], ["Menu", true]);
  doc.redo();
  doc.saved(clone(doc.template!), doc.tag()!);
  assert.equal(doc.canUndo, false);
});

test("a generated design is one undoable edit and keeps the name unless renamed", () => {
  const generated = withSlider().template;
  generated.name = "Generated";
  const doc = new MenuDocument();
  assert.equal(doc.applyGenerated(generated), false);
  doc.open(blankTemplate("mine", "Mine"));
  assert.equal(doc.applyGenerated(generated), true);
  assert.deepEqual([doc.template!.id, doc.template!.name, doc.template!.widgets.length], ["mine", "Mine", 1]);
  doc.template!.widgets[0].label = "Changed";
  assert.equal(generated.widgets[0].label, "Amount", "the reply itself is not shared");
  doc.undo();
  assert.equal(doc.template!.widgets.length, 0);
  doc.applyGenerated(generated, { id: "generated", name: "Generated" });
  assert.deepEqual([doc.template!.id, doc.template!.name], ["generated", "Generated"]);
});
