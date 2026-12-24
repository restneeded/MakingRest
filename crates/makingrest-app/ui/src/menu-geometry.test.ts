import test from "node:test";
import assert from "node:assert/strict";
import { applyResize, boundsOf, clampRect, dropRectAt, fitOffset, hitHandle, holds, rectBetween, snapValue, touches, type Rect } from "./menu-geometry.ts";

const canvas = { width: 460, height: 560 };
const base: Rect = { x: 20, y: 20, w: 100, h: 50 };

test("a move is cut short where the block would leave the canvas", () => {
  assert.equal(snapValue(13), 16);
  assert.equal(snapValue(11), 8);
  const block = boundsOf([base, { x: 300, y: 60, w: 60, h: 40 }]);
  assert.deepEqual(block, { x: 20, y: 20, w: 340, h: 80 });
  assert.deepEqual(fitOffset(block, { dx: 13, dy: -7 }, canvas), { dx: 13, dy: -7 });
  assert.deepEqual(fitOffset(block, { dx: 200, dy: -200 }, canvas), { dx: 100, dy: -20 });
});

test("a box drawn in any direction finds what it touches and what it holds", () => {
  const box = rectBetween({ x: 60, y: 90 }, { x: 10, y: 10 });
  assert.deepEqual(box, { x: 10, y: 10, w: 50, h: 80 });
  assert.deepEqual([touches(box, base), holds(box, base)], [true, false]);
  assert.deepEqual([touches(box, { x: 60, y: 10, w: 5, h: 5 }), holds({ x: 10, y: 10, w: 110, h: 60 }, base)], [false, true]);
});

test("each of the eight handles moves the right edges", () => {
  const east = applyResize(base, "e", 30, 0, canvas, { snap: false });
  assert.deepEqual(east, { x: 20, y: 20, w: 130, h: 50 });
  const west = applyResize(base, "w", 20, 0, canvas, { snap: false });
  assert.deepEqual(west, { x: 40, y: 20, w: 80, h: 50 });
  const south = applyResize(base, "s", 0, 30, canvas, { snap: false });
  assert.deepEqual(south, { x: 20, y: 20, w: 100, h: 80 });
  const north = applyResize(base, "n", 0, 15, canvas, { snap: false });
  assert.deepEqual(north, { x: 20, y: 35, w: 100, h: 35 });
  const se = applyResize(base, "se", 25, 15, canvas, { snap: false });
  assert.deepEqual(se, { x: 20, y: 20, w: 125, h: 65 });
  const nw = applyResize(base, "nw", -10, -5, canvas, { snap: false });
  assert.deepEqual(nw, { x: 10, y: 15, w: 110, h: 55 });
  const ne = applyResize(base, "ne", 10, -5, canvas, { snap: false });
  assert.deepEqual(ne, { x: 20, y: 15, w: 110, h: 55 });
  const sw = applyResize(base, "sw", -10, 5, canvas, { snap: false });
  assert.deepEqual(sw, { x: 10, y: 20, w: 110, h: 55 });
});

test("resize snaps to the grid, honors minimums, and stops at the canvas edge", () => {
  const snapped = applyResize(base, "e", 13, 0, canvas, { snap: true });
  assert.equal(snapped.x, 20);
  assert.equal(snapped.w, 116); // right edge 133 snaps to 136, so width is 116
  const tiny = applyResize(base, "w", 500, 0, canvas, { snap: false });
  assert.equal(tiny.w, 8);
  assert.equal(tiny.x, 112);
  const beyond = applyResize(base, "se", 1000, 1000, canvas, { snap: false });
  assert.deepEqual(beyond, { x: 20, y: 20, w: 440, h: 540 });
  const northwest = applyResize(base, "nw", -100, -100, canvas, { snap: false });
  assert.deepEqual(northwest, { x: 0, y: 0, w: 120, h: 70 });
});

test("shift corner resizing keeps the aspect ratio and clamps as a pair", () => {
  const grown = applyResize(base, "se", 40, 0, canvas, { snap: false, keepAspect: true });
  assert.deepEqual(grown, { x: 20, y: 20, w: 140, h: 70 });
  const shrunk = applyResize(base, "se", -40, 0, canvas, { snap: false, keepAspect: true });
  assert.deepEqual(shrunk, { x: 20, y: 20, w: 60, h: 30 });
  const fromNorthWest = applyResize(base, "nw", -20, 0, canvas, { snap: false, keepAspect: true });
  assert.deepEqual(fromNorthWest, { x: 0, y: 10, w: 120, h: 60 });
  const edge = applyResize({ x: 360, y: 510, w: 100, h: 50 }, "se", 200, 200, canvas, { snap: false, keepAspect: true });
  assert.ok(edge.x + edge.w <= canvas.width + 1e-9);
  assert.ok(edge.y + edge.h <= canvas.height + 1e-9);
  assert.ok(Math.abs(edge.w / edge.h - 2) < 1e-6);
});

test("clamp, drop, and handle hit testing", () => {
  assert.deepEqual(clampRect({ x: -20, y: 600, w: 100, h: 50 }, canvas), { x: 0, y: 510, w: 100, h: 50 });
  const dropped = dropRectAt(101, 203, 120, 32, canvas, true);
  assert.deepEqual(dropped, { x: 40, y: 184, w: 120, h: 32 });
  assert.equal(hitHandle(base, 20, 20), "nw");
  assert.equal(hitHandle(base, 120, 20), "ne");
  assert.equal(hitHandle(base, 120, 70), "se");
  assert.equal(hitHandle(base, 20, 70), "sw");
  assert.equal(hitHandle(base, 70, 20), "n");
  assert.equal(hitHandle(base, 120, 45), "e");
  assert.equal(hitHandle(base, 70, 70), "s");
  assert.equal(hitHandle(base, 20, 45), "w");
  assert.equal(hitHandle(base, 70, 45), null);
});
