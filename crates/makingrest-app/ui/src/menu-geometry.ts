// Pure geometry for the overlay menu builder: snapping, clamping, fitting, resizing from
// any of the eight handles, and hit testing. No DOM here, so Node's test runner covers it.

export interface Rect { x: number; y: number; w: number; h: number; }
export interface CanvasSize { width: number; height: number; }
export type Handle = "n" | "ne" | "e" | "se" | "s" | "sw" | "w" | "nw";

export const GRID = 8;
export const MIN_WIDGET_W = 8;
export const MIN_WIDGET_H = 8;

export interface ResizeOptions {
  snap?: boolean;
  grid?: number;
  keepAspect?: boolean;
  minW?: number;
  minH?: number;
}

export function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), Math.max(min, max));
}

export function snapValue(value: number, grid = GRID): number {
  if (!Number.isFinite(value) || grid <= 0) return value;
  return Math.round(value / grid) * grid;
}

/** Keeps a rectangle inside the canvas, at least the minimum size. */
export function clampRect(rect: Rect, canvas: CanvasSize, minW = MIN_WIDGET_W, minH = MIN_WIDGET_H): Rect {
  const w = clamp(rect.w, Math.min(minW, canvas.width), canvas.width);
  const h = clamp(rect.h, Math.min(minH, canvas.height), canvas.height);
  const x = clamp(rect.x, 0, canvas.width - w);
  const y = clamp(rect.y, 0, canvas.height - h);
  return { x, y, w, h };
}

/** The smallest rectangle around all of these. */
export function boundsOf(rects: Rect[]): Rect {
  const x = Math.min(...rects.map((r) => r.x));
  const y = Math.min(...rects.map((r) => r.y));
  return { x, y, w: Math.max(...rects.map((r) => r.x + r.w)) - x, h: Math.max(...rects.map((r) => r.y + r.h)) - y };
}

/** The rectangle between two corners, in any order. */
export function rectBetween(a: { x: number; y: number }, b: { x: number; y: number }): Rect {
  return { x: Math.min(a.x, b.x), y: Math.min(a.y, b.y), w: Math.abs(a.x - b.x), h: Math.abs(a.y - b.y) };
}

export function touches(a: Rect, b: Rect): boolean {
  return a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
}

/** Whether `inner` lies wholly inside `outer`. */
export function holds(outer: Rect, inner: Rect): boolean {
  const slack = 0.001;
  return inner.x >= outer.x - slack && inner.y >= outer.y - slack
    && inner.x + inner.w <= outer.x + outer.w + slack && inner.y + inner.h <= outer.y + outer.h + slack;
}

export interface Offset { dx: number; dy: number; }

/** As much of a move as keeps the whole block on the canvas. */
export function fitOffset(block: Rect, { dx, dy }: Offset, canvas: CanvasSize): Offset {
  return {
    dx: clamp(block.x + dx, 0, canvas.width - block.w) - block.x,
    dy: clamp(block.y + dy, 0, canvas.height - block.h) - block.y,
  };
}

/** Resizes from an edge or corner handle and keeps the rectangle on the canvas. */
export function applyResize(
  start: Rect,
  handle: Handle,
  dx: number,
  dy: number,
  canvas: CanvasSize,
  options: ResizeOptions = {},
): Rect {
  const snap = options.snap !== false;
  const grid = options.grid ?? GRID;
  const minW = Math.min(options.minW ?? MIN_WIDGET_W, canvas.width);
  const minH = Math.min(options.minH ?? MIN_WIDGET_H, canvas.height);
  const west = handle.includes("w");
  const east = handle.includes("e");
  const north = handle.includes("n");
  const south = handle.includes("s");
  if (options.keepAspect && (west !== east) && (north !== south)) {
    return resizeAspect(start, handle, dx, dy, canvas, snap, grid, minW, minH);
  }

  let left = start.x;
  let right = start.x + start.w;
  let top = start.y;
  let bottom = start.y + start.h;
  if (west) left = start.x + dx;
  if (east) right = start.x + start.w + dx;
  if (north) top = start.y + dy;
  if (south) bottom = start.y + start.h + dy;
  if (snap) {
    if (west) left = snapValue(left, grid);
    if (east) right = snapValue(right, grid);
    if (north) top = snapValue(top, grid);
    if (south) bottom = snapValue(bottom, grid);
  }
  if (west) left = clamp(left, 0, right - minW);
  if (east) right = clamp(right, left + minW, canvas.width);
  if (north) top = clamp(top, 0, bottom - minH);
  if (south) bottom = clamp(bottom, top + minH, canvas.height);
  // A fixed opposite edge still has to fit on the canvas if the start was unusual.
  left = clamp(left, 0, Math.max(0, canvas.width - minW));
  top = clamp(top, 0, Math.max(0, canvas.height - minH));
  right = clamp(right, left + minW, canvas.width);
  bottom = clamp(bottom, top + minH, canvas.height);
  return { x: left, y: top, w: right - left, h: bottom - top };
}

function resizeAspect(
  start: Rect,
  handle: Handle,
  dx: number,
  dy: number,
  canvas: CanvasSize,
  snap: boolean,
  grid: number,
  minW: number,
  minH: number,
): Rect {
  const aspect = start.w / start.h;
  const west = handle.includes("w");
  const north = handle.includes("n");
  const anchorX = west ? start.x + start.w : start.x;
  const anchorY = north ? start.y + start.h : start.y;
  const maxW = west ? anchorX : canvas.width - anchorX;
  const maxH = north ? anchorY : canvas.height - anchorY;
  const rawW = Math.abs(start.w + (handle.includes("e") ? dx : -dx));
  const rawH = Math.abs(start.h + (handle.includes("s") ? dy : -dy));
  let w: number;
  let h: number;
  // Use the axis the pointer moved more, relative to the widget's own size.
  if (Math.abs(dx) / start.w >= Math.abs(dy) / start.h) {
    w = rawW;
    h = w / aspect;
  } else {
    h = rawH;
    w = h * aspect;
  }
  if (snap) {
    w = snapValue(w, grid);
    h = w / aspect;
  }
  const fitW = Math.min(w, maxW);
  const fitH = Math.min(fitW / aspect, maxH);
  w = Math.max(fitH * aspect, Math.min(fitW, minW));
  h = Math.max(Math.min(fitH, maxH), minH);
  if (w > maxW) {
    w = maxW;
    h = w / aspect;
  }
  if (h > maxH) {
    h = maxH;
    w = h * aspect;
  }
  const x = west ? anchorX - w : anchorX;
  const y = north ? anchorY - h : anchorY;
  return { x, y, w, h };
}

/** The handle under a logical canvas point, corners before edges, or null. */
export function hitHandle(rect: Rect, px: number, py: number, radius = 7): Handle | null {
  const points: [Handle, number, number][] = [
    ["nw", rect.x, rect.y],
    ["ne", rect.x + rect.w, rect.y],
    ["se", rect.x + rect.w, rect.y + rect.h],
    ["sw", rect.x, rect.y + rect.h],
    ["n", rect.x + rect.w / 2, rect.y],
    ["e", rect.x + rect.w, rect.y + rect.h / 2],
    ["s", rect.x + rect.w / 2, rect.y + rect.h],
    ["w", rect.x, rect.y + rect.h / 2],
  ];
  for (const [handle, hx, hy] of points) {
    if (Math.abs(px - hx) <= radius && Math.abs(py - hy) <= radius) return handle;
  }
  return null;
}

/** A drop rectangle centered on the pointer, snapped and clamped onto the canvas. */
export function dropRectAt(
  px: number,
  py: number,
  w: number,
  h: number,
  canvas: CanvasSize,
  snap = true,
  grid = GRID,
): Rect {
  let x = px - w / 2;
  let y = py - h / 2;
  if (snap) {
    x = snapValue(x, grid);
    y = snapValue(y, grid);
  }
  return clampRect({ x, y, w, h }, canvas);
}
