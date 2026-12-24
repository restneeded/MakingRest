// Where the parts of a brick go, in which colours, and which values a slider can take. This
// is the contract between the builder's canvas and the generated overlay menu: both have to
// match layout.json and layout-2.json in fixtures/menu. Rectangles are logical pixels on the
// menu's canvas and
// never depend on how wide a text turns out, since the two sides measure text differently.
import type { MenuAlign, MenuStyle, MenuWidget, MenuWidgetKind } from "./api";
import { clamp, type Rect } from "./menu-geometry.ts";
import { isControl } from "./menu-links.ts";

/** Red, green, blue, alpha, each 0 to 255. */
export type Rgba = [number, number, number, number];

const GAP = 8;
const INSET = 8;
const ROW = 16;
const CHECK = 18;
const GRAB = 12;
const GRAB_PAD = 2;
/** What a colour picker leaves free around its colour, and the height of the line under a tab. */
const EDGE = 2;
const SLIDER_VALUE = 64;
/** A brick narrower than this has no room for a label beside its control. */
const SPLIT_MIN = 48;
const CONTROL_SHARE = 0.55;

export interface WidgetLayout {
  /** Where the label text goes, or null for a brick that shows none. */
  label: Rect | null;
  align: MenuAlign;
  /** The part that is filled, and that reacts to the pointer on a control. */
  control: Rect | null;
  /** Where a slider's number, a keybind's key, or a list's choice goes, in the style's text
   *  colour, or a status's text, in the mark colour. */
  value: Rect | null;
  valueAlign: MenuAlign | null;
  /** The label text. */
  text: Rgba | null;
  fill: Rgba | null;
  border: Rgba | null;
  /** The check mark, slider grab, arrow, line under the open tab, or text of a status. */
  mark: Rgba | null;
}

/** A colour with its own alpha scaled by `alpha`, or null while it is not a valid one. */
export function rgba(hex: string, alpha = 1): Rgba | null {
  const m = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})?$/i.exec(hex);
  if (!m) return null;
  const [r, g, b, a] = [m[1], m[2], m[3], m[4] ?? "ff"].map((part) => parseInt(part, 16));
  return [r, g, b, Math.round((a / 255) * clamp(alpha, 0, 1) * 255)];
}

/** Only a label and a button take the brick's own alignment. */
export function labelAlign(widget: MenuWidget): MenuAlign {
  if (widget.kind === "label") return widget.align ?? "left";
  if (widget.kind === "button") return widget.align ?? "center";
  return "left";
}

/** Where a text of this width starts. One too wide for its area starts at the left and is cut. */
export function textX(area: Rect, width: number, align: MenuAlign): number {
  const free = Math.max(0, area.w - width);
  return area.x + (align === "center" ? free / 2 : align === "right" ? free : 0);
}

const inset = (r: Rect): Rect => (r.w > INSET * 2 ? { ...r, x: r.x + INSET, w: r.w - INSET * 2 } : r);

export function layoutWidget(widget: MenuWidget, style: MenuStyle): WidgetLayout {
  const { x, y, w, h, color } = widget;
  const box: Rect = { x, y, w, h };
  const named = !!widget.label.trim();
  const out: WidgetLayout = {
    label: null, align: labelAlign(widget), control: null, value: null, valueAlign: null,
    text: null, fill: null, border: null, mark: null,
  };
  if (!["panel", "group", "separator"].includes(widget.kind)) out.text = rgba(color || style.text);

  switch (widget.kind) {
    case "panel":
    case "group":
      out.control = box;
      // The brick's own fill brings its own alpha; the shared one follows the menu's opacity.
      out.fill = color ? rgba(color) : rgba(style.panel, style.opacity);
      out.border = rgba(style.accent, 0.22);
      if (widget.kind === "group" && named && w > 24 && h >= 24) {
        out.label = { x: x + 12, y: y + 8, w: w - 24, h: ROW };
        out.text = rgba(style.accent);
      }
      return out;
    case "label":
      if (named) out.label = box;
      return out;
    case "separator":
      out.control = { x, y: y + h / 2 - 0.5, w, h: 1 };
      out.fill = color ? rgba(color) : rgba(style.text, 0.18);
      return out;
    case "button":
      out.control = box;
      out.fill = rgba(style.accent, 0.22);
      if (named) out.label = inset(box);
      return out;
  }

  if (isControl(widget.kind)) out.fill = rgba(style.text, 0.12);
  if (widget.kind !== "keybind" && widget.kind !== "color_picker") out.mark = rgba(style.accent);
  if (widget.kind === "tabs") {
    // The pages share the control in equal widths.
    out.control = box;
  } else if (widget.kind === "checkbox") {
    const side = Math.min(CHECK, w, h);
    out.control = { x, y: y + (h - side) / 2, w: side, h: side };
    const used = side + GAP;
    if (named && w > used) out.label = { x: x + used, y, w: w - used, h };
  } else if (isSlider(widget.kind)) {
    // The label and the number share a row above the slider, which takes the rest.
    const row = Math.min(ROW, h / 2);
    const valueW = Math.min(SLIDER_VALUE, w / 2);
    out.value = { x: x + w - valueW, y, w: valueW, h: row };
    out.valueAlign = "right";
    out.control = { x, y: y + row, w, h: h - row };
    const labelW = w - valueW - GAP;
    if (named && labelW > 0) out.label = { x, y, w: labelW, h: row };
  } else {
    const split = named && w >= SPLIT_MIN;
    const controlW = split ? Math.round((w - GAP) * CONTROL_SHARE) : w;
    const control = { x: x + w - controlW, y, w: controlW, h };
    if (split) out.label = { x, y, w: w - GAP - controlW, h };
    if (widget.kind === "status") {
      // Its own colour is for the text that changes.
      out.text = rgba(style.text);
      out.mark = rgba(color || style.accent);
      out.value = control;
      out.valueAlign = split ? "right" : "left";
      return out;
    }
    out.control = control;
    if (widget.kind === "keybind") {
      out.value = inset(control);
      out.valueAlign = "center";
    } else if (widget.kind !== "color_picker") {
      out.value = { ...control, x: control.x + INSET, w: Math.max(0, control.w - INSET - comboArrow(control).w) };
      out.valueAlign = "left";
    }
  }
  return out;
}

/** The square at the right end of a combo or multi-select with its arrow. */
export function comboArrow(control: Rect): Rect {
  const w = Math.min(control.h, control.w / 2);
  return { x: control.x + control.w - w, y: control.y, w, h: control.h };
}

/** One of the pages that share the control of tabs, and the line under it while it is open. */
export function tabRects(control: Rect, count: number, at: number): { tab: Rect; line: Rect } {
  const w = control.w / count;
  const tab = { x: control.x + w * at, y: control.y, w, h: control.h };
  return { tab, line: { ...tab, y: tab.y + tab.h - EDGE, h: EDGE } };
}

/** The colour inside the control of a picker, or null where there is no room for it. */
export function swatchRect(control: Rect): Rect | null {
  if (control.w <= EDGE * 2 || control.h <= EDGE * 2) return null;
  return { x: control.x + EDGE, y: control.y + EDGE, w: control.w - EDGE * 2, h: control.h - EDGE * 2 };
}

/** What a closed multi-select shows. */
export function choiceText(options: string[], on: string[]): string {
  const chosen = options.filter((option) => on.includes(option));
  if (chosen.length === 1) return chosen[0];
  return !chosen.length ? "None" : chosen.length === options.length ? "All" : `${chosen.length} of ${options.length}`;
}

/** What a status shows. Without a text that is whether a game is attached. */
export function statusText(text: string, attached: boolean): string {
  return text.split(/[ \t\r\n]+/).filter(Boolean).join(" ") || (attached ? "attached" : "not attached");
}

// ----- sliders -----

export const isSlider = (kind: MenuWidgetKind) => kind === "slider" || kind === "int_slider";

export interface SliderRange { min: number; max: number; step: number; }

export function sliderRange(widget: MenuWidget): SliderRange {
  return { min: widget.min ?? 0, max: widget.max ?? 100, step: widget.step ?? 1 };
}

/** The grab inside the slider's control, for a value. */
export function sliderGrab(control: Rect, { min, max }: SliderRange, value: number): Rect {
  const w = Math.min(GRAB, Math.max(0, control.w - GRAB_PAD * 2));
  const part = max > min ? clamp((value - min) / (max - min), 0, 1) : 0;
  return {
    x: control.x + GRAB_PAD + part * Math.max(0, control.w - GRAB_PAD * 2 - w),
    y: control.y + GRAB_PAD, w, h: Math.max(0, control.h - GRAB_PAD * 2),
  };
}

/** The value, not yet on a step, that puts the middle of the grab at `px`. */
export function sliderAt(control: Rect, { min, max }: SliderRange, px: number): number {
  const grab = Math.min(GRAB, Math.max(0, control.w - GRAB_PAD * 2));
  const travel = control.w - GRAB_PAD * 2 - grab;
  const part = travel > 0 ? clamp((px - control.x - GRAB_PAD - grab / 2) / travel, 0, 1) : 0;
  return min + part * (max - min);
}

function decimals(value: number): number {
  let n = 0;
  while (n < 6 && Number(value.toFixed(n)) !== value) n += 1;
  return n;
}

/** The nearest value the slider can stop at. Steps count from `min`, and `max` can always be
 *  reached even when it is not on a step. */
export function snapSlider({ min, max, step }: SliderRange, raw: number): number {
  if (!(max > min)) return min;
  const wanted = clamp(raw, min, max);
  if (!(step > 0)) return wanted;
  const on = min + Math.round((wanted - min) / step) * step;
  if (on > max || max - wanted < Math.abs(wanted - on)) return max;
  return Number(on.toFixed(Math.max(decimals(min), decimals(step))));
}

/** A slider value as shown, always with the decimals its range, step, and default need. */
export function sliderText(widget: MenuWidget, value: number): string {
  const { min, max, step } = sliderRange(widget);
  const start = typeof widget.default === "number" ? widget.default : min;
  return value.toFixed(Math.max(...[min, max, step, start].map(decimals)));
}
