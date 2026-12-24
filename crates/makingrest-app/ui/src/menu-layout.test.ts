// The layout contract, against the cases shared with the overlay generator.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import type { MenuTemplate, MenuWidget } from "./api";
import type { Rect } from "./menu-geometry.ts";
import {
  choiceText, comboArrow, isSlider, layoutWidget, rgba, sliderAt, sliderGrab, sliderRange, sliderText, snapSlider, statusText,
  swatchRect, tabRects, textX,
} from "./menu-layout.ts";
import { validateTemplate } from "./menu-model.ts";
import { startValue } from "./menu-preview.ts";

type Box = [number, number, number, number];
const read = (name: string) => JSON.parse(readFileSync(new URL(`../../../../fixtures/menu/${name}`, import.meta.url), "utf8"));
const fixture = read("layout.json");
const fixtures = [fixture, read("layout-2.json")];
// The backend reads a schema 1 file as schema 2.
const templates: MenuTemplate[] = fixtures.map((f) => ({ ...f.template, schema: 2 }));

function near(found: Rect | null, expected: Box | undefined, what: string) {
  if (!expected || !found) {
    assert.equal(found, expected ?? null, what);
    return;
  }
  [found.x, found.y, found.w, found.h].forEach((n, i) =>
    assert.ok(Math.abs(n - expected[i]) < 0.001, `${what}: ${JSON.stringify(found)} is not ${expected}`));
}

test("the layout cases are valid templates with every kind of brick, in the same order", () => {
  assert.deepEqual(templates.flatMap(validateTemplate), []);
  assert.equal(new Set(templates.flatMap((t) => t.widgets.map((w) => w.kind))).size, 14);
  for (const [n, { widgets }] of fixtures.entries()) {
    assert.deepEqual(widgets.map((w: { id: string }) => w.id), templates[n].widgets.map((w) => w.id));
  }
});

for (const [template, at, expected] of fixtures.flatMap((f, n) => f.widgets.map((w: any, i: number) => [templates[n], i, w]))) {
  test(`layout agrees with the shared case: ${expected.id}`, () => {
    const widget: MenuWidget = template.widgets[at];
    const found = layoutWidget(widget, template.style);
    for (const part of ["label", "control", "value"] as const) near(found[part], expected[part], part);
    assert.equal(found.align, expected.align);
    assert.equal(found.valueAlign, expected.value_align ?? null);
    for (const color of ["text", "fill", "border", "mark"] as const) {
      assert.deepEqual(found[color], expected[color] ?? null, color);
    }
    const control = found.control!;
    near(isSlider(widget.kind) ? sliderGrab(control, sliderRange(widget), Number(startValue(widget))) : null, expected.grab, "grab");
    near(widget.kind === "combo" || widget.kind === "multi_select" ? comboArrow(control) : null, expected.arrow, "arrow");
  });
}

test("text starts where the shared cases say", () => {
  for (const { align, area: [x, y, w, h], width, x: expected } of fixture.text) {
    assert.equal(textX({ x, y, w, h }, width, align), expected, `${align} ${width}`);
  }
});

test("slider steps agree with the shared cases", () => {
  for (const { min, max, step, raw, value, text } of fixture.steps) {
    const widget = { kind: "slider", min, max, step } as MenuWidget;
    const found = snapSlider(sliderRange(widget), raw);
    assert.deepEqual([found, sliderText(widget, found)], [value, text], `${raw} in ${min}..${max} by ${step}`);
  }
});

test("no part leaves its brick, however small", () => {
  const [template] = templates;
  for (const { kind } of templates.flatMap((t) => t.widgets)) {
    for (const [w, h] of [[8, 8], [20, 12], [47, 9], [48, 40], [300, 200]]) {
      const widget = { id: "a", kind, label: "Label", x: 5, y: 7, w, h } as MenuWidget;
      const { label, control, value } = layoutWidget(widget, template.style);
      for (const part of [label, control, value]) {
        if (!part) continue;
        assert.ok(part.w >= 0 && part.h >= 0 && part.x >= 5 && part.y >= 7
          && part.x + part.w <= 5 + w + 0.001 && part.y + part.h <= 7 + h + 0.001,
        `${kind} ${w}x${h}: ${JSON.stringify(part)}`);
      }
    }
  }
});

test("tabs share their width, a swatch leaves an edge, and short texts say what is on", () => {
  const control = { x: 10, y: 20, w: 90, h: 30 };
  assert.deepEqual(tabRects(control, 3, 1), { tab: { x: 40, y: 20, w: 30, h: 30 }, line: { x: 40, y: 48, w: 30, h: 2 } });
  assert.deepEqual(swatchRect(control), { x: 12, y: 22, w: 86, h: 26 });
  assert.equal(swatchRect({ ...control, h: 4 }), null);
  const options = ["A", "B", "C"];
  assert.deepEqual([[], ["B"], ["C", "A"], ["C", "B", "A"], ["Gone"]].map((on) => choiceText(options, on)), ["None", "B", "2 of 3", "All", "None"]);
  assert.equal(choiceText(["A"], ["A"]), "A", "the only option goes by its name");
  assert.deepEqual([statusText(" 3 \n players", false), statusText(" ", true), statusText("", false)], ["3 players", "attached", "not attached"]);
});

test("the pointer finds the value whose grab is under it, and stops at both ends", () => {
  const control = { x: 32, y: 0, w: 280, h: 18 };
  const range = { min: 0, max: 10, step: 0.5 };
  const grab = sliderGrab(control, range, 2.5);
  assert.equal(sliderAt(control, range, grab.x + grab.w / 2), 2.5);
  assert.deepEqual([sliderAt(control, range, -500), sliderAt(control, range, 5000)], [0, 10]);
});

test("a colour that is not valid yet has no value", () => {
  assert.equal(rgba("gold"), null);
  assert.deepEqual(rgba("#ffffff80", 0.5), [255, 255, 255, 64]);
});
