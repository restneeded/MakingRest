import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import type { MenuTemplate, MenuWidget } from "./api";
import {
  addWidget, alignWidgets, blankTemplate, bricksIn, clone, copyWidgets, type Diagnostic, distributeWidgets, duplicateWidgets,
  errorsIn, marker, MenuDocument, moveWidgets, pasteWidgets, problemsAt, removeWidgets, resizeCanvas, resizeWidget,
  setOptions, setSliderValue, sliderValue, slugify, uniqueBind, uniqueTemplateId, uniqueTemplateName, validateTemplate,
  withContents,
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
  const [copy] = duplicateWidgets(template, [slider.id]);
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
  const [copy] = duplicateWidgets(template, [button.id]);
  assert.ok(!("bind" in copy));
  assert.deepEqual([copy.action, button.bind], ["reset", "reset_all"]);
  duplicateWidgets(template, [copy.id]);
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

// ----- groups and many bricks at once -----

/** A 200 x 120 group at 40, 40 with a checkbox and a slider in it, and a button outside. */
function grouped(): MenuTemplate {
  const template = blankTemplate("menu", "Menu");
  addWidget(template, "group", { x: 40, y: 40, w: 200, h: 120 });
  addWidget(template, "checkbox", { x: 56, y: 72, w: 120, h: 28 });
  addWidget(template, "slider", { x: 56, y: 112, w: 160, h: 36 });
  addWidget(template, "button", { x: 300, y: 400, w: 100, h: 32 });
  return template;
}
const by = (template: MenuTemplate, id: string) => template.widgets.find((w) => w.id === id)!;
const at = (template: MenuTemplate, ...ids: string[]) => ids.map((id) => [by(template, id).x, by(template, id).y]);
const inside = (template: MenuTemplate, id: string) => withContents(template, [id]).map((w) => w.id);
const GROUP = ["group-1", "checkbox-1", "slider-1"];

test("a brick added on a group is in it, and one left on it by hand is once the template is open", () => {
  const template = grouped();
  assert.deepEqual(inside(template, "group-1"), GROUP);
  assert.deepEqual(validateTemplate(template), []);
  for (const w of template.widgets) delete w.group;
  assert.deepEqual(inside(template, "group-1"), ["group-1"]);
  const doc = new MenuDocument();
  doc.open(template);
  assert.deepEqual(inside(doc.template!, "group-1"), GROUP);
  assert.equal(doc.dirty, false);
  doc.applyGenerated(template);
  assert.deepEqual(inside(doc.template!, "group-1"), GROUP);
});

test("a group moves as a unit: contents keep their offsets, at the edges too", () => {
  const template = grouped();
  assert.equal(moveWidgets(template, ["group-1"], 13, 6, "group-1"), true);
  assert.deepEqual(at(template, ...GROUP), [[56, 48], [72, 80], [72, 120]], "the group's own corner is on the grid");
  moveWidgets(template, ["group-1"], 5000, 5000);
  assert.deepEqual(at(template, ...GROUP), [[260, 440], [276, 472], [276, 512]]);
  assert.equal(moveWidgets(template, ["group-1"], 10, 0), false, "it is at the edge already");
  assert.deepEqual(at(template, "button-1"), [[300, 400]]);
  moveWidgets(template, ["group-1"], -5000, -5000);
  assert.deepEqual(at(template, ...GROUP), [[0, 0], [16, 32], [16, 72]]);
  assert.deepEqual(validateTemplate(template), []);
});

test("contents that stick out of their group count when it is kept on the canvas", () => {
  const template = grouped();
  by(template, "slider-1").w = 300;
  moveWidgets(template, ["group-1"], 5000, 0);
  assert.deepEqual(at(template, "group-1", "slider-1"), [[144, 40], [160, 112]]);
  assert.deepEqual(validateTemplate(template), []);
});

test("a group passing over other bricks leaves them, and a brick changes groups when it is moved", () => {
  const template = grouped();
  moveWidgets(template, ["group-1"], 240, 320);
  assert.deepEqual(inside(template, "group-1"), GROUP, "the button under it now did not join");
  moveWidgets(template, ["button-1"], 1, 0);
  assert.deepEqual(inside(template, "group-1"), [...GROUP, "button-1"], "it joins when it is moved there itself");
  moveWidgets(template, ["checkbox-1"], -300, -300);
  assert.deepEqual(inside(template, "group-1"), ["group-1", "slider-1", "button-1"]);
  assert.ok(!("group" in by(template, "checkbox-1")));
});

test("a brick selected with its group moves once, and groups inside groups go along", () => {
  const template = grouped();
  moveWidgets(template, ["group-1", "checkbox-1"], 8, 0);
  assert.deepEqual(at(template, "group-1", "checkbox-1"), [[48, 40], [64, 72]]);
  const outer = addWidget(template, "group", { x: 0, y: 0, w: 280, h: 200 });
  outer.z = 0;
  moveWidgets(template, ["group-1"], 0, 8);
  assert.equal(by(template, "group-1").group, "group-2");
  assert.deepEqual(inside(template, "group-2"), [...GROUP, "group-2"]);
  moveWidgets(template, ["group-2"], 10, 10);
  assert.deepEqual(at(template, "group-1", "checkbox-1", "group-2"), [[58, 58], [74, 90], [10, 10]]);
});

test("groups that name each other do not hold each other", () => {
  const template = blankTemplate("menu", "Menu");
  for (const id of ["a", "b"]) Object.assign(addWidget(template, "group", { x: 0, y: 0, w: 100, h: 100 }), { id });
  by(template, "a").group = "b";
  by(template, "b").group = "a";
  assert.deepEqual([inside(template, "a"), inside(template, "b")], [["a", "b"], ["b"]]);
  assert.equal(removeWidgets(template, ["a"]), true);
  assert.equal(template.widgets.length, 0);
});

test("a resized group takes in the loose bricks it surrounds and lets go of others", () => {
  const template = grouped();
  assert.equal(resizeWidget(template, "group-1", { x: 40, y: 40, w: 200, h: 120 }), false);
  resizeWidget(template, "group-1", { x: 40, y: 40, w: 400, h: 400 });
  assert.deepEqual(inside(template, "group-1"), [...GROUP, "button-1"]);
  assert.deepEqual(at(template, "checkbox-1"), [[56, 72]], "its contents stay where they are");
  resizeWidget(template, "group-1", { x: 40, y: 40, w: 200, h: 64 });
  assert.deepEqual(inside(template, "group-1"), ["group-1", "checkbox-1"]);
});

test("a duplicated group has its own contents, with the same offsets and no bind names", () => {
  const template = grouped();
  by(template, "checkbox-1").bind = "aim";
  const added = duplicateWidgets(template, ["group-1", "slider-1"]);
  assert.deepEqual(added.map((w) => w.id), ["group-copy-1"]);
  const copies = ["group-copy-1", "checkbox-copy-1", "slider-copy-1"];
  assert.deepEqual(at(template, ...copies), [[56, 56], [72, 88], [72, 128]]);
  assert.deepEqual([inside(template, "group-1"), inside(template, "group-copy-1")], [GROUP, copies],
    "though each lies over the other");
  assert.deepEqual(template.widgets.map((w) => w.bind).filter(Boolean), ["aim"]);
  duplicateWidgets(template, ["group-1"]);
  assert.deepEqual(at(template, "group-copy-2"), [[72, 72]], "not on top of the first copy");
  assert.deepEqual(validateTemplate(template), []);
  moveWidgets(template, ["group-1"], 5000, 5000);
  const [last] = duplicateWidgets(template, ["group-1"]);
  assert.deepEqual([last.x, last.y], [244, 424], "back from the corner, where there is room");
});

test("deleting a group deletes what is in it, and a brick deleted alone leaves the group", () => {
  const template = grouped();
  removeWidgets(template, ["slider-1"]);
  assert.deepEqual(template.widgets.map((w) => w.id), ["group-1", "checkbox-1", "button-1"]);
  removeWidgets(template, ["group-1"]);
  assert.deepEqual(template.widgets.map((w) => w.id), ["button-1"]);
  assert.equal(removeWidgets(template, ["group-1"]), false);
});

test("a selection box picks what it touches, but a group or panel only when it is all inside", () => {
  const template = grouped();
  assert.deepEqual(bricksIn(template, { x: 50, y: 60, w: 20, h: 20 }), ["checkbox-1"]);
  assert.deepEqual(bricksIn(template, { x: 50, y: 60, w: 300, h: 400 }), ["checkbox-1", "slider-1", "button-1"]);
  assert.deepEqual(bricksIn(template, { x: 0, y: 0, w: 460, h: 560 }), ["group-1", "button-1"], "a group stands for its contents");
  assert.deepEqual(bricksIn(template, { x: 0, y: 0, w: 30, h: 30 }), []);
});

function row(): MenuTemplate {
  const template = blankTemplate("menu", "Menu");
  addWidget(template, "label", { x: 10, y: 10, w: 50, h: 20 });
  addWidget(template, "label", { x: 100, y: 50, w: 30, h: 30 });
  addWidget(template, "label", { x: 200, y: 100, w: 100, h: 40 });
  return template;
}
const labels = ["label-1", "label-2", "label-3"];

test("bricks line up on each edge of the space they take", () => {
  for (const [edge, places] of [
    ["left", [[10, 10], [10, 50], [10, 100]]],
    ["center", [[130, 10], [140, 50], [105, 100]]],
    ["right", [[250, 10], [270, 50], [200, 100]]],
    ["top", [[10, 10], [100, 10], [200, 10]]],
    ["middle", [[10, 65], [100, 60], [200, 55]]],
    ["bottom", [[10, 120], [100, 110], [200, 100]]],
  ] as const) {
    const template = row();
    assert.equal(alignWidgets(template, labels, edge), true);
    assert.deepEqual(at(template, ...labels), places, edge);
    assert.equal(alignWidgets(template, labels, edge), false, "nothing is left to do");
  }
  assert.equal(alignWidgets(row(), ["label-1"], "right"), false);
});

test("distributing makes equal gaps between bricks of any size, in any order", () => {
  const template = row();
  const ids = ["label-3", "label-1", "label-2"];
  distributeWidgets(template, ids, "x");
  assert.deepEqual(at(template, ...labels), [[10, 10], [115, 50], [200, 100]], "55 px between each");
  distributeWidgets(template, ids, "y");
  assert.deepEqual(at(template, ...labels), [[10, 10], [115, 50], [200, 100]], "20 px between each already");
  assert.equal(distributeWidgets(template, labels, "y"), false);
  assert.equal(distributeWidgets(row(), ["label-1", "label-2"], "x"), false);
});

test("aligning a group takes its contents along, and never lines them up with it", () => {
  const template = grouped();
  assert.equal(alignWidgets(template, GROUP, "left"), false, "that is one block");
  alignWidgets(template, [...GROUP, "button-1"], "right");
  assert.deepEqual(at(template, ...GROUP), [[200, 40], [216, 72], [216, 112]]);
});

test("a group pasted into another template keeps its ids, offsets, and contents", () => {
  const source = grouped();
  by(source, "checkbox-1").bind = "aim";
  const copied = copyWidgets(source, ["group-1"]);
  moveWidgets(source, ["group-1"], 50, 50);
  const target = blankTemplate("other", "Other");
  addWidget(target, "button", { x: 60, y: 60, w: 100, h: 32 });
  const { added, renamed } = pasteWidgets(target, copied);
  assert.deepEqual([added.map((w) => w.id), renamed], [["group-1"], []]);
  assert.deepEqual(at(target, ...GROUP), [[40, 40], [56, 72], [56, 112]], "as it was when it was copied");
  assert.deepEqual(inside(target, "group-1"), GROUP, "without the button that was there");
  assert.equal(by(target, "checkbox-1").bind, "aim");
  by(target, "checkbox-1").label = "Changed";
  assert.equal(copied[1].label, "Enable option", "what was copied is not shared");
  assert.deepEqual(validateTemplate(target), []);
});

test("pasting renames taken ids and bind names, and keeps groups apart", () => {
  const template = grouped();
  by(template, "checkbox-1").bind = "aim";
  by(template, "slider-1").bind = "aim_2";
  const copied = copyWidgets(template, ["group-1"]);
  const first = pasteWidgets(template, copied);
  assert.deepEqual(first.renamed, [{ from: "aim", to: "aim_3" }, { from: "aim_2", to: "aim_4" }]);
  assert.deepEqual([first.added[0].id, first.added[0].x, first.added[0].y], ["group-2", 56, 56]);
  assert.equal(pasteWidgets(template, copied).added[0].x, 72);
  assert.deepEqual(inside(template, "group-1"), GROUP);
  assert.deepEqual(inside(template, "group-2"), ["group-2", "checkbox-2", "slider-2"]);
  assert.deepEqual(validateTemplate(template), []);

  const target = blankTemplate("other", "Other");
  addWidget(target, "checkbox", rect).bind = "aim";
  assert.deepEqual(pasteWidgets(target, copied).renamed, [{ from: "aim", to: "aim_3" }], "aim_2 is still free for its own brick");
  assert.deepEqual(validateTemplate(target), []);
});

test("a taken bind name gets a number that is free and still fits", () => {
  assert.equal(uniqueBind("aim", new Set(["speed"])), "aim");
  assert.equal(uniqueBind("aim", new Set(["aim", "aim_2"])), "aim_3");
  assert.equal(uniqueBind("aim_9", new Set(["aim_9"])), "aim_2");
  const long = `${"a".repeat(61)}_bc`;
  const next = uniqueBind(long, new Set([long]));
  assert.equal(next, `${"a".repeat(61)}_2`);
  assert.ok(isBind(next));
});

test("a block pasted into a smaller menu is brought onto its canvas", () => {
  const source = grouped();
  const target = blankTemplate("small", "Small");
  target.canvas = { width: 220, height: 160 };
  pasteWidgets(target, copyWidgets(source, ["group-1"]));
  assert.deepEqual(at(target, ...GROUP), [[20, 40], [36, 72], [36, 112]]);
  const tiny = blankTemplate("tiny", "Tiny");
  tiny.canvas = { width: 160, height: 160 };
  pasteWidgets(tiny, copyWidgets(source, ["group-1", "button-1"]));
  assert.deepEqual(validateTemplate(tiny), []);
});

test("a shrinking canvas moves a group in as a whole while it fits", () => {
  const template = grouped();
  moveWidgets(template, ["group-1"], 220, 0);
  resizeCanvas(template, "width", 300);
  assert.deepEqual(at(template, ...GROUP), [[100, 40], [116, 72], [116, 112]]);
  resizeCanvas(template, "width", 160);
  assert.deepEqual(validateTemplate(template), []);
});

test("fractions neither push bricks off the canvas nor change offsets", () => {
  const template = grouped();
  for (const [dx, dy] of [[0.1, 0.2], [33.333, 1 / 3], [-5000, -5000], [0.7, 0.1], [5000, 5000]]) {
    moveWidgets(template, ["group-1"], dx, dy);
    const [group, box] = [by(template, "group-1"), by(template, "checkbox-1")];
    assert.deepEqual([(box.x - group.x).toFixed(3), (box.y - group.y).toFixed(3)], ["16.000", "32.000"]);
    assert.deepEqual(validateTemplate(template), []);
  }
});
