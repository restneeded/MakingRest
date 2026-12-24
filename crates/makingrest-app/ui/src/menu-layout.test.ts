// The layout contract, against the cases shared with the overlay generator.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import type { MenuTemplate, MenuWidget } from "./api";
import type { Rect } from "./menu-geometry.ts";
import {
  comboArrow, layoutWidget, rgba, sliderAt, sliderGrab, sliderRange, sliderText, snapSlider, textX,
} from "./menu-layout.ts";
import { validateTemplate } from "./menu-model.ts";
import { startValue } from "./menu-preview.ts";

type Box = [number, number, number, number];
const fixture = JSON.parse(readFileSync(new URL("../../../../fixtures/menu/layout.json", import.meta.url), "utf8"));
const template: MenuTemplate = fixture.template;

function near(found: Rect | null, expected: Box | undefined, what: string) {
  if (!expected || !found) {
    assert.equal(found, expected ?? null, what);
    return;
  }
  [found.x, found.y, found.w, found.h].forEach((n, i) =>
    assert.ok(Math.abs(n - expected[i]) < 0.001, `${what}: ${JSON.stringify(found)} is not ${expected}`));
}

test("the layout cases are a valid template with every kind of brick, in the same order", () => {
  assert.deepEqual(validateTemplate(template), []);
  assert.equal(new Set(template.widgets.map((w) => w.kind)).size, 9);
  assert.deepEqual(fixture.widgets.map((w: { id: string }) => w.id), template.widgets.map((w) => w.id));
});

for (const [at, expected] of fixture.widgets.entries()) {
  test(`layout agrees with the shared case: ${expected.id}`, () => {
    const widget = template.widgets[at];
    const found = layoutWidget(widget, template.style);
    for (const part of ["label", "control", "value"] as const) near(found[part], expected[part], part);
    assert.equal(found.align, expected.align);
    assert.equal(found.valueAlign, expected.value_align ?? null);
    for (const color of ["text", "fill", "border", "mark"] as const) {
      assert.deepEqual(found[color], expected[color] ?? null, color);
    }
    const control = found.control!;
    near(widget.kind === "slider" ? sliderGrab(control, sliderRange(widget), Number(startValue(widget))) : null, expected.grab, "grab");
    near(widget.kind === "combo" ? comboArrow(control) : null, expected.arrow, "arrow");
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
  for (const { kind } of template.widgets) {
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
