// The overlay menu being edited: its rules, its edits, and its undo history. No page here,
// so Node's test runner covers it. The rules are those of `MenuTemplate::diagnostics` in
// makingrest-wbcore, and both are tested against the diagnostics cases in fixtures/menu.
import type { MenuCondition, MenuPage, MenuStyle, MenuTemplate, MenuWidget, MenuWidgetKind } from "./api";
import { boundsOf, clamp, clampRect, fitOffset, GRID, holds, type Offset, type Rect, snapValue, touches } from "./menu-geometry.ts";
import { isBind, isReservedBind } from "./menu-binds.ts";
import { canonicalKey, MAX_KEY_NAME } from "./menu-keys.ts";
import {
  checkLinks, dependsOn, isControl, isOpen, type LinkField, openPage, type Pages, relink, relinkOptions, same, setLink,
  sharesPage, unlink, widgetIn,
} from "./menu-links.ts";

const SCHEMA = 2;
const MAX_UNDO = 50;
/** What a C++ `int` holds. */
const MIN_INT = -2147483648;
const MAX_INT = 2147483647;
const DEFAULT_STYLE: MenuStyle = {
  background: "#0E0E10", panel: "#17171A", text: "#F2F2F0", accent: "#D7C7A3", radius: 6, opacity: 0.94,
};

export function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

// ----- rules -----

export type Severity = "error" | "warning";
/** One problem, tied to the field that has to change. `widget` is null for the template itself. */
export interface Diagnostic { severity: Severity; widget: string | null; field: string; message: string; }

export function isHexColor(text: string): boolean {
  return /^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$/.test(text);
}

const isSlug = (text: string) => /^[a-z0-9][a-z0-9_-]{0,63}$/.test(text);

/** Every problem in the template, in template then widget order. */
export function validateTemplate(template: MenuTemplate): Diagnostic[] {
  const found: Diagnostic[] = [];
  const error = (field: string, message: string) => found.push({ severity: "error", widget: null, field, message });
  const { id, canvas, style } = template;

  if (template.schema !== SCHEMA) error("schema", `menu template \`${id}\` uses schema ${template.schema}; this build supports schema ${SCHEMA}`);
  if (!isSlug(id)) error("id", `menu template id \`${id}\` must be 1 to 64 lowercase letters, digits, '-' or '_'`);
  const name = template.name.trim();
  if (!name) error("name", "a menu template needs a name");
  else if ([...name].length > 120) error("name", "a menu template name can be at most 120 characters");

  for (const side of ["width", "height"] as const) {
    if (!within(canvas[side], 160, 2000)) {
      error(`canvas.${side}`, `canvas ${side} must be between 160 and 2000 logical pixels, not ${canvas[side]}`);
    }
  }
  for (const key of ["background", "panel", "text", "accent"] as const) {
    if (!isHexColor(style[key])) error(`style.${key}`, `style.${key} \`${style[key]}\` is not a #RRGGBB or #RRGGBBAA colour`);
  }
  if (!within(style.radius, 0, 64)) error("style.radius", "style.radius must be between 0 and 64");
  if (!within(style.opacity, 0, 1)) error("style.opacity", "style.opacity must be between 0 and 1");

  const seen = new Set<string>();
  const binds = new Set<string>();
  for (const widget of template.widgets) {
    const add = (severity: Severity) => (field: string, message: string) => {
      found.push({ severity, widget: widget.id, field, message });
    };
    if (seen.has(widget.id)) add("error")("id", `duplicate widget id \`${widget.id}\``);
    seen.add(widget.id);
    if (widget.bind != null) {
      if (binds.has(widget.bind)) add("error")("bind", `duplicate bind name \`${widget.bind}\``);
      binds.add(widget.bind);
    }
    checkWidget(widget, template, add("error"), add("warning"));
    checkLinks(widget, template, add("error"));
  }
  return found;
}

/** Whether a brick of this kind holds a value the cheat can read. */
export function canBind(kind: MenuWidgetKind): boolean {
  return !["label", "separator", "group", "panel"].includes(kind);
}

type Report = (field: string, message: string) => void;

function within(value: number, min: number, max: number): boolean {
  return Number.isFinite(value) && value >= min && value <= max;
}

function checkWidget(widget: MenuWidget, { canvas }: MenuTemplate, error: Report, warning: Report) {
  const { id, kind, options } = widget;
  // A missing optional value may be null once it has been through JSON.
  const value = widget.default ?? undefined;
  const has = (field: "min" | "max" | "step" | "z") => widget[field] != null;

  if (!isSlug(id)) error("id", `widget id \`${id}\` must be lowercase letters, digits, '-' or '_'`);
  for (const [at, size, limit] of [["x", "w", canvas.width], ["y", "h", canvas.height]] as const) {
    for (const field of [at, size]) {
      if (!Number.isFinite(widget[field])) error(field, `widget \`${id}\` ${field} must be a finite number`);
    }
    if (widget[size] <= 0) error(size, `widget \`${id}\` ${size} must be greater than zero`);
    const end = widget[at] + widget[size];
    if (widget[at] < 0) {
      error(at, `widget \`${id}\` starts at ${at} ${widget[at]}, outside the canvas`);
    } else if (end > limit + 0.001) {
      // The size is what has to change only when no position would fit.
      error(widget[size] > limit ? size : at, `widget \`${id}\` ends at ${at} ${end}, outside the canvas, which ends at ${limit}`);
    }
  }
  if (has("z") && !within(widget.z!, -100, 100)) error("z", `widget \`${id}\` z-order ${widget.z} is outside -100 to 100`);
  else if (has("z") && !Number.isInteger(widget.z)) error("z", `widget \`${id}\` z-order must be a whole number`);
  if (widget.color != null && !isHexColor(widget.color)) {
    error("color", `widget \`${id}\` colour \`${widget.color}\` is not a #RRGGBB or #RRGGBBAA colour`);
  }
  for (const field of ["min", "max", "step"] as const) {
    if (has(field) && !Number.isFinite(widget[field])) error(field, `widget \`${id}\` ${field} must be a finite number`);
  }
  if (has("step") && widget.step! <= 0) error("step", `widget \`${id}\` step must be positive`);
  if (kind !== "slider" && kind !== "int_slider" && has("min") && has("max") && widget.max! <= widget.min!) {
    error("max", `widget \`${id}\` max (${widget.max}) must be greater than min (${widget.min})`);
  }
  if (options && !options.length) error("options", `widget \`${id}\` needs at least one option`);
  if (options?.some((option) => !option.trim())) {
    error("options", `widget \`${id}\` has an empty ${kind === "tabs" || kind === "multi_select" ? "option" : "combo option"}`);
  }

  switch (kind) {
    case "checkbox":
      if (value !== undefined && typeof value !== "boolean") error("default", `checkbox \`${id}\` default must be true or false`);
      break;
    case "slider":
      checkSlider(widget, error, warning);
      break;
    case "int_slider": {
      const odd = (["min", "max", "step", "default"] as const).filter((field) => {
        const n = widget[field];
        // One that is not finite has been reported already.
        return typeof n === "number" && Number.isFinite(n) && !(Number.isInteger(n) && n >= MIN_INT && n <= MAX_INT);
      });
      for (const field of odd) error(field, `int_slider \`${id}\` ${field} must be a whole number from ${MIN_INT} to ${MAX_INT}`);
      if (!odd.length) checkSlider(widget, error, warning);
      break;
    }
    case "combo":
    case "tabs":
    case "multi_select":
      checkChoices(widget, error, warning);
      break;
    case "color_picker":
      if (value !== undefined && !(typeof value === "string" && isHexColor(value))) {
        error("default", `color_picker \`${id}\` default must be a #RRGGBB or #RRGGBBAA colour`);
      }
      break;
    case "status":
      if (value !== undefined && typeof value !== "string") error("default", `status \`${id}\` default must be text`);
      break;
    case "keybind": {
      const text = widget.key?.trim() ?? "";
      const key = canonicalKey(text);
      const length = [...text].length;
      if (!text) error("key", `keybind \`${id}\` needs a key, such as F1 or INSERT`);
      else if (length > MAX_KEY_NAME) error("key", `keybind \`${id}\` key is ${length} characters long; key names have at most ${MAX_KEY_NAME}`);
      else if (!key) error("key", `keybind \`${id}\` key \`${text}\` is not a known key, such as F1, INSERT or MOUSE4`);
      if (value !== undefined && typeof value !== "string") error("default", `keybind \`${id}\` default must be text`);
      else if (value !== undefined && key && canonicalKey(value) !== key) warning("default", `keybind \`${id}\` default is ignored; its key is ${key}`);
      break;
    }
    default:
      if (value !== undefined) error("default", `${kind} \`${id}\` does not use a default value`);
  }
  if (widget.mode != null && kind !== "keybind") error("mode", `${kind} \`${id}\` does not use a key mode`);
  if (widget.action != null && kind !== "button") error("action", `${kind} \`${id}\` does not use an action`);
  if (widget.bind != null) {
    if (!canBind(kind)) error("bind", `${kind} \`${id}\` has no value to bind`);
    else if (!isBind(widget.bind)) error("bind", `bind name of \`${id}\` must be 1 to 64 lowercase letters, digits or single '_', starting with a letter`);
    else if (isReservedBind(widget.bind)) error("bind", `bind name \`${widget.bind}\` is reserved in the generated C++`);
  }
}

function checkSlider({ id, kind, default: value, min: low, max: high, step }: MenuWidget, error: Report, warning: Report) {
  const min = low ?? 0;
  const max = high ?? 100;
  if (max <= min) error("max", `${kind} \`${id}\` max (${max}) must be greater than min (${min})`);
  else if (step != null && step > max - min) {
    warning("step", `${kind} \`${id}\` step (${step}) is larger than its whole range ${min}..${max}`);
  }
  if (value == null) return;
  if (typeof value !== "number") error("default", `${kind} \`${id}\` default must be a number`);
  // Against a backwards range every default is outside; only the range needs fixing.
  else if (max > min && (value < min || value > max)) {
    error("default", `${kind} \`${id}\` default ${value} is outside ${min}..${max}`);
  }
}

/** The options and default of a combo, tabs, or multi-select. */
function checkChoices({ id, kind, options, default: value }: MenuWidget, error: Report, warning: Report) {
  if (!options) { error("options", `${kind} \`${id}\` needs an options list`); return; }
  const twice = options.find((option, at) => options.indexOf(option) !== at);
  // Pages and the options of a multi-select are found by name.
  if (twice !== undefined) (kind === "combo" ? warning : error)("options", `${kind} \`${id}\` lists \`${twice}\` more than once`);
  if (value == null) return;
  const several = kind === "multi_select";
  const chosen: unknown[] | null = several ? (Array.isArray(value) ? value : null) : [value];
  if (!chosen?.every((text) => typeof text === "string")) {
    error("default", `${kind} \`${id}\` default must be ${several ? "a list of text" : "text"}`);
    return;
  }
  const unknown = chosen.find((text) => !options.includes(text as string));
  if (options.length && unknown !== undefined) error("default", `${kind} \`${id}\` default \`${unknown}\` is not one of its options`);
}

export const errorsIn = (found: Diagnostic[]) => found.filter((d) => d.severity === "error");

/** What a marker on a field or a brick shows, or null without a problem there. */
export function marker(found: Diagnostic[]): { severity: Severity; text: string } | null {
  if (!found.length) return null;
  return { severity: errorsIn(found).length ? "error" : "warning", text: found.map((d) => d.message).join("\n") };
}

/** Problems on one brick, or on the template itself for null, and on one field if given. */
export function problemsAt(found: Diagnostic[], widget: string | null, field?: string): Diagnostic[] {
  return found.filter((d) => d.widget === widget && (field === undefined || d.field === field));
}

// ----- ids and new things -----

export function slugify(name: string): string {
  let out = "";
  let dash = false;
  for (const ch of name) {
    if (/[A-Za-z0-9]/.test(ch)) {
      if (dash && out) out += "-";
      dash = false;
      out += ch.toLowerCase();
    } else {
      dash = true;
    }
    if (out.length >= 48) break;
  }
  return out.replace(/^-+|-+$/g, "") || "menu";
}

/** A template id not in `taken`, which are file names and so match in any case. */
export function uniqueTemplateId(name: string, taken: string[]): string {
  const used = new Set(taken.map((id) => id.toLowerCase()));
  const base = slugify(name);
  let id = base;
  for (let n = 2; used.has(id); n += 1) id = `${base}-${n}`;
  return id;
}

export function uniqueTemplateName(base: string, taken: string[]): string {
  const used = new Set(taken.map((name) => name.toLowerCase()));
  let name = base;
  for (let n = 2; used.has(name.toLowerCase()); n += 1) name = `${base} ${n}`;
  return name;
}

export function uniqueWidgetId(template: MenuTemplate, base: string): string {
  const safe = slugify(base);
  let n = 1;
  while (template.widgets.some((w) => w.id === `${safe}-${n}`)) n += 1;
  return `${safe}-${n}`;
}

export function blankTemplate(id: string, name: string): MenuTemplate {
  return { schema: SCHEMA, id, name, canvas: { width: 460, height: 560 }, style: { ...DEFAULT_STYLE }, widgets: [] };
}

export function defaultZ(kind: MenuWidgetKind): number {
  if (kind === "panel") return 0;
  if (kind === "group") return 1;
  if (kind === "separator") return 2;
  return 3;
}

const STARTING: Record<MenuWidgetKind, Partial<MenuWidget> & { label: string }> = {
  label: { label: "Label text" },
  checkbox: { label: "Enable option", default: true },
  slider: { label: "Amount", default: 5, min: 0, max: 10, step: 1 },
  keybind: { label: "Toggle key", key: "F1" },
  combo: { label: "Choice", options: ["Option 1", "Option 2"], default: "Option 1" },
  button: { label: "Button", align: "center" },
  group: { label: "Group" },
  panel: { label: "" },
  separator: { label: "" },
  tabs: { label: "", options: ["Page 1", "Page 2"] },
  int_slider: { label: "Count", default: 5, min: 0, max: 10, step: 1 },
  multi_select: { label: "Items", options: ["Item 1", "Item 2", "Item 3"], default: ["Item 1"] },
  color_picker: { label: "Colour", default: "#FF4040" },
  status: { label: "Status" },
};

// ----- groups -----
// A group brick holds the bricks whose `group` names it, and they go where it goes. The
// functions below keep that name up to date: a brick joins the group it is put into, and a
// group passing over other bricks does not pick them up. The generated menu knows nothing of
// groups, so the page and the condition of a group are written on what is in it as well.
//
// `pages` says which pages are open in the builder: only bricks that are seen take part.

/** Whether `a` is drawn before, and so below, `b`. */
function isUnder({ widgets }: MenuTemplate, a: MenuWidget, b: MenuWidget): boolean {
  const by = (a.z ?? defaultZ(a.kind)) - (b.z ?? defaultZ(b.kind));
  return by ? by < 0 : widgets.indexOf(a) < widgets.indexOf(b);
}

const area = (r: Rect) => r.w * r.h;

/** The group a brick names. One that is not the larger of the two does not count, so groups
 *  never hold each other in a ring. */
function groupOf(template: MenuTemplate, widget: MenuWidget): MenuWidget | undefined {
  if (widget.group == null) return undefined;
  return template.widgets.find((g) => g.kind === "group" && g.id === widget.group && g !== widget
    && (area(g) > area(widget) || (area(g) === area(widget) && isUnder(template, g, widget))));
}

/** Names the group each of these bricks is in. One that was "moved" belongs to the smallest
 *  group it now lies wholly inside; one that is to "stay" keeps its own while its middle is
 *  still there. Both take on the page and condition of a group they join. In a template just
 *  "opened" the bricks are only named, and nothing about when they show is changed. */
function regroup(template: MenuTemplate, widgets: MenuWidget[], how: "moved" | "stay" | "opened", pages: Pages = {}) {
  const groups = template.widgets.filter((w) => w.kind === "group");
  if (!groups.length) return;
  for (const widget of widgets) {
    const own = groupOf(template, widget);
    const middle = { x: widget.x + widget.w / 2, y: widget.y + widget.h / 2, w: 0, h: 0 };
    const kept = own && holds(own, middle) ? own : undefined;
    const seen = how !== "opened" && isOpen(template, widget, pages);
    const around = groups
      .filter((g) => g !== widget && holds(g, widget) && isUnder(template, g, widget)
        && (seen ? isOpen(template, g, pages) : sharesPage(template, widget, g)))
      .sort((a, b) => area(a) - area(b) || Number(b === own) - Number(a === own) || (isUnder(template, a, b) ? 1 : -1));
    const group = how === "moved" ? around[0] ?? kept : kept ?? around[0];
    if (group) widget.group = group.id;
    // A name that is no group here is not ours to drop.
    else if (groups.some((g) => g.id === widget.group)) delete widget.group;
    if (how !== "opened" && group !== own) changeGroup(template, widget, own, group);
  }
}

/** Gives a brick the page and condition of the group it joins. It keeps a condition of its
 *  own, and gives back one that came from the group it leaves. */
function changeGroup(template: MenuTemplate, widget: MenuWidget, from?: MenuWidget, to?: MenuWidget) {
  if (to?.page && !sharesPage(template, widget, to)) setPage(template, [widget.id], to.page);
  const own = widget.visible_when;
  if (!own || same(own, from?.visible_when)) setCondition(template, [widget.id], "visible_when", to?.visible_when);
}

/** The bricks with these ids and everything inside the groups among them, in template order. */
export function withContents(template: MenuTemplate, ids: string[]): MenuWidget[] {
  const inside = (widget: MenuWidget): boolean => {
    if (ids.includes(widget.id)) return true;
    const group = groupOf(template, widget);
    return !!group && inside(group);
  };
  return template.widgets.filter(inside);
}

/** Those of the bricks that are not already inside another one of them. */
export function outermost(template: MenuTemplate, ids: string[]): MenuWidget[] {
  return template.widgets.filter((widget) => {
    if (!ids.includes(widget.id)) return false;
    for (let g = groupOf(template, widget); g; g = groupOf(template, g)) if (ids.includes(g.id)) return false;
    return true;
  });
}

/** The bricks a selection box picks: those it touches, except that a panel or group, which
 *  lies behind others, has to be wholly inside. A group stands for its contents. */
export function bricksIn(template: MenuTemplate, box: Rect, pages: Pages = {}): string[] {
  const hit = template.widgets.filter((w) => isOpen(template, w, pages)
    && (w.kind === "panel" || w.kind === "group" ? holds(box, w) : touches(box, w)));
  return outermost(template, hit.map((w) => w.id)).map((w) => w.id);
}

// ----- pages and conditions -----

/** Runs an edit and says whether it changed any brick. */
function changes(template: MenuTemplate, apply: () => void): boolean {
  const before = JSON.stringify(template.widgets);
  apply();
  return JSON.stringify(template.widgets) !== before;
}

/** Each brick that an edit of these ids is about, with what it was given by the one of them
 *  that holds it. That is null for the bricks named themselves. */
function targets(template: MenuTemplate, ids: string[], field: LinkField) {
  return withContents(template, ids).map((widget) => {
    let holder = widget;
    while (!ids.includes(holder.id)) holder = groupOf(template, holder)!;
    return { widget, given: holder === widget ? null : { value: clone(holder[field] ?? null) } };
  });
}

/** Puts bricks, and what is in the groups among them, on a page, or with none on every page.
 *  What is on a page of tabs that go along stays there. */
export function setPage(template: MenuTemplate, ids: string[], page: MenuPage | undefined): boolean {
  return changes(template, () => {
    const all = targets(template, ids, "page");
    for (const { widget, given } of all) {
      if (all.some((other) => other.widget.id === widget.page?.tabs)) continue;
      if (!page && given && !same(widget.page, given.value)) continue;
      setLink(template, widget, "page", page);
    }
  });
}

/** Sets when bricks are shown or enabled. A group is not enabled itself, so that goes to every
 *  control in it. What is in a group keeps a `visible_when` of its own. A brick that the
 *  condition depends on is left out, such as the checkbox that enables the rest of its group. */
export function setCondition(
  template: MenuTemplate, ids: string[], field: "visible_when" | "enabled_when", when: MenuCondition | undefined,
): boolean {
  return changes(template, () => {
    for (const { widget, given } of targets(template, ids, field)) {
      if (field === "enabled_when") setLink(template, widget, field, isControl(widget.kind) ? when : undefined);
      else if (!given || !widget.visible_when || same(widget.visible_when, given.value)) setLink(template, widget, field, when);
    }
  });
}

/** The link these bricks have in common, "mixed" when they differ, or undefined for none. */
export function linkOf<F extends LinkField>(template: MenuTemplate, ids: string[], field: F): MenuWidget[F] | "mixed" {
  const widgets = field === "enabled_when"
    ? withContents(template, ids).filter((w) => isControl(w.kind) || (ids.includes(w.id) && w.enabled_when))
    : template.widgets.filter((w) => ids.includes(w.id));
  const first = widgets.find((w) => w[field] != null)?.[field];
  if (first == null) return undefined;
  const other = field === "page" ? (first as MenuPage).tabs : (first as MenuCondition).control;
  // One that the condition depends on cannot have it.
  const alike = widgets.every((w) => same(w[field], first) || (w[field] == null && other != null && dependsOn(template, other, w.id)));
  return alike ? first : "mixed";
}

/** The bricks of these kinds that the ones with these ids can be made to depend on. */
export function linkChoices(template: MenuTemplate, ids: string[], field: LinkField, kinds: readonly MenuWidgetKind[]): MenuWidget[] {
  const all = withContents(template, ids);
  return template.widgets.filter((choice) => {
    const free = (w: MenuWidget) => !dependsOn(template, choice.id, w.id);
    return kinds.includes(choice.kind) && (field === "enabled_when" ? all.some((w) => isControl(w.kind) && free(w)) : all.every(free));
  });
}

/** Gives a brick another id, and tells everything that names it. Says what is wrong with an id
 *  that cannot be used, or returns null. */
export function renameWidget(template: MenuTemplate, id: string, next: string): string | null {
  const widget = widgetIn(template, id);
  if (!widget || next === id) return null;
  if (!isSlug(next)) return "An id is 1 to 64 lowercase letters, digits, '-' or '_', and starts with a letter or digit.";
  if (widgetIn(template, next)) return `Another brick already has the id ${next}.`;
  widget.id = next;
  // With two bricks of one id, the other keeps what names it.
  if (widgetIn(template, id)) return null;
  for (const other of template.widgets) {
    if (widget.kind === "group" && other.group === id) other.group = next;
    relink(other, (named) => (named === id ? next : named));
  }
  return null;
}

// ----- edits -----
// Each changes the template in place. One that returns false changed nothing.

/** Without the last bits of a sum of fractions, which could put a brick off the canvas. */
const tidy = (n: number) => Math.round(n * 1000) / 1000 + 0;

function shift(widgets: MenuWidget[], { dx, dy }: Offset) {
  for (const widget of widgets) {
    if (dx) widget.x = tidy(widget.x + dx);
    if (dy) widget.y = tidy(widget.y + dy);
  }
}

/** Moves each brick by its own offset, with its contents and only as far as they all fit. */
function moveEach(template: MenuTemplate, moves: [MenuWidget, Offset][], pages: Pages): boolean {
  const fitted = moves
    .map(([widget, by]) => {
      const block = withContents(template, [widget.id]);
      return { widget, block, by: fitOffset(boundsOf(block), by, template.canvas) };
    })
    .filter(({ by }) => tidy(by.dx) || tidy(by.dy));
  for (const { block, by } of fitted) shift(block, by);
  regroup(template, fitted.map(({ widget }) => widget), "moved", pages);
  return fitted.length > 0;
}

/** Moves bricks and their contents as one block. With `snapTo`, that brick lands on the grid. */
export function moveWidgets(template: MenuTemplate, ids: string[], dx: number, dy: number, snapTo?: string, pages: Pages = {}): boolean {
  const lead = template.widgets.find((w) => w.id === snapTo);
  const wanted = lead ? { dx: snapValue(lead.x + dx) - lead.x, dy: snapValue(lead.y + dy) - lead.y } : { dx, dy };
  const block = withContents(template, ids);
  if (!block.length) return false;
  const by = fitOffset(boundsOf(block), wanted, template.canvas);
  return moveEach(template, outermost(template, ids).map((widget) => [widget, by]), pages);
}

/** Gives one brick another place and size, leaving its contents where they are. A group
 *  takes in the loose bricks it then surrounds and lets go of those it no longer does. */
export function resizeWidget(template: MenuTemplate, id: string, { x, y, w, h }: Rect, pages: Pages = {}): boolean {
  const widget = template.widgets.find((other) => other.id === id);
  if (!widget || (widget.x === x && widget.y === y && widget.w === w && widget.h === h)) return false;
  const contents = template.widgets.filter((other) => groupOf(template, other) === widget);
  Object.assign(widget, { x, y, w, h });
  regroup(template, [widget], "moved", pages);
  if (widget.kind === "group") {
    const loose = template.widgets.filter((other) => !groupOf(template, other) && holds(widget, other) && isOpen(template, other, pages));
    regroup(template, [...contents, ...loose], "stay", pages);
  }
  return true;
}

export function removeWidgets(template: MenuTemplate, ids: string[]): boolean {
  const gone = withContents(template, ids);
  template.widgets = template.widgets.filter((w) => !gone.includes(w));
  unlink(template, gone);
  return gone.length > 0;
}

export type AlignEdge = "left" | "center" | "right" | "top" | "middle" | "bottom";

/** Lines bricks up on one edge or middle of the space they take together. */
export function alignWidgets(template: MenuTemplate, ids: string[], edge: AlignEdge, pages: Pages = {}): boolean {
  const widgets = outermost(template, ids);
  if (widgets.length < 2) return false;
  const all = boundsOf(widgets);
  const offset = (w: MenuWidget): Offset => {
    switch (edge) {
      case "left": return { dx: all.x - w.x, dy: 0 };
      case "center": return { dx: all.x + (all.w - w.w) / 2 - w.x, dy: 0 };
      case "right": return { dx: all.x + all.w - w.w - w.x, dy: 0 };
      case "top": return { dx: 0, dy: all.y - w.y };
      case "middle": return { dx: 0, dy: all.y + (all.h - w.h) / 2 - w.y };
      case "bottom": return { dx: 0, dy: all.y + all.h - w.h - w.y };
    }
  };
  return moveEach(template, widgets.map((w) => [w, offset(w)]), pages);
}

/** Makes the gaps between bricks equal. The first and the last stay where they are. */
export function distributeWidgets(template: MenuTemplate, ids: string[], axis: "x" | "y", pages: Pages = {}): boolean {
  const size = axis === "x" ? "w" : "h";
  const widgets = outermost(template, ids).sort((a, b) => a[axis] + a[size] / 2 - b[axis] - b[size] / 2);
  if (widgets.length < 3) return false;
  const first = widgets[0];
  const last = widgets[widgets.length - 1];
  const middle = widgets.slice(1, -1);
  let at = first[axis] + first[size];
  const gap = (last[axis] - at - middle.reduce((sum, w) => sum + w[size], 0)) / (middle.length + 1);
  return moveEach(template, middle.map((w) => {
    at += gap;
    const by = at - w[axis];
    at += w[size];
    return [w, axis === "x" ? { dx: by, dy: 0 } : { dx: 0, dy: by }];
  }), pages);
}

/** Copies of bricks and their contents, to put into this or another template. */
export function copyWidgets(template: MenuTemplate, ids: string[]): MenuWidget[] {
  const outer = outermost(template, ids);
  return withContents(template, ids).map((widget) => {
    const copy = clone(widget);
    if (outer.includes(widget)) delete copy.group;
    return copy;
  });
}

interface Inserting {
  /** How far down and right of where they came from the bricks go. */
  start: number;
  newId: (source: MenuWidget) => string;
  /** Whether the copies can depend on the bricks that the originals did. */
  keepLinks: boolean;
  pages: Pages;
}

/** Adds copied bricks as one block, further on where a brick already is. Copies that depend on
 *  each other go on doing so. Returns the outermost of the new ones, and how many lost a page
 *  or a condition because the brick it names is not here. */
function insert(template: MenuTemplate, copied: MenuWidget[], { start, newId, keepLinks, pages }: Inserting) {
  if (!copied.length) return { outer: [], unlinked: 0 };
  const { canvas } = template;
  const block = boundsOf(copied);
  const lead = copied.find((w) => w.group == null) ?? copied[0];
  const steps = Array.from({ length: 8 }, (_, n) => n * GRID * 2);
  const tries = [...steps.map((n) => start + n), ...steps.slice(1).map((n) => -n)]
    .map((n) => fitOffset(block, { dx: n, dy: n }, canvas));
  const free = ({ dx, dy }: Offset) => !template.widgets.some((w) => isOpen(template, w, pages)
    && w.x === tidy(lead.x + dx) && w.y === tidy(lead.y + dy) && w.w === lead.w && w.h === lead.h);
  const by = tries.find(free) ?? tries[0];

  const ids = new Map<string, string>();
  const added = copied.map((source) => {
    const copy = clone(source);
    copy.id = newId(source);
    ids.set(source.id, copy.id);
    template.widgets.push(copy);
    return copy;
  });
  shift(added, by);
  const lost = added.filter((copy) => relink(copy, (id) => ids.get(id) ?? (keepLinks && widgetIn(template, id) ? id : undefined)));
  const outer: MenuWidget[] = [];
  for (const copy of added) {
    // Only a block larger than the canvas still has bricks to bring in here.
    Object.assign(copy, clampRect(copy, canvas, 0, 0));
    const group = copy.group == null ? undefined : ids.get(copy.group);
    if (group) copy.group = group;
    else { delete copy.group; outer.push(copy); }
  }
  // Copied on a page that is closed now, they go to the open one.
  for (const { page } of outer.filter((copy) => copy.page && !isOpen(template, copy, pages)).map(clone)) {
    const open = openPage(widgetIn(template, page!.tabs)!, pages);
    for (const copy of added) if (open !== undefined && same(copy.page, page)) copy.page!.name = open;
  }
  regroup(template, outer, "moved", pages);
  return { outer, unlinked: lost.length };
}

/** Duplicates bricks with their contents, beside the originals. */
export function duplicateWidgets(template: MenuTemplate, ids: string[], pages: Pages = {}): MenuWidget[] {
  const copied = copyWidgets(template, ids);
  // Two bricks cannot share a member of the generated state.
  for (const copy of copied) delete copy.bind;
  const newId = ({ kind }: MenuWidget) => uniqueWidgetId(template, `${kind}-copy`);
  return insert(template, copied, { start: GRID * 2, newId, keepLinks: true, pages }).outer;
}

/** A bind name not in `taken`: `aim` becomes `aim_2`, and `aim_2` becomes `aim_3`. */
export function uniqueBind(name: string, taken: Set<string>): string {
  if (!taken.has(name)) return name;
  const base = name.replace(/_\d+$/, "");
  for (let n = 2; ; n += 1) {
    const end = `_${n}`;
    const bind = base.slice(0, 64 - end.length).replace(/_+$/, "") + end;
    if (!taken.has(bind)) return bind;
  }
}

export interface Pasted {
  /** The outermost of the new bricks. */
  added: MenuWidget[];
  /** Bind names that were taken here, with what they became. */
  renamed: { from: string; to: string }[];
  /** How many lost a page or condition, because it named a brick of another template. */
  unlinked: number;
}

/** Adds copied bricks to a template. They keep their ids and bind names where those are free.
 *  `from` is the id of the template they were copied in. */
export function pasteWidgets(template: MenuTemplate, copied: MenuWidget[], from?: string, pages: Pages = {}): Pasted {
  const taken = new Set(template.widgets.flatMap((w) => w.bind ?? []));
  const renamed: Pasted["renamed"] = [];
  const sources = clone(copied);
  // A new name must not take one that another copied brick can keep.
  const coming = sources.flatMap((w) => w.bind ?? []);
  for (const source of sources) {
    if (source.bind == null) continue;
    const bind = source.bind;
    if (taken.has(bind)) {
      source.bind = uniqueBind(bind, new Set([...taken, ...coming]));
      renamed.push({ from: bind, to: source.bind });
    }
    taken.add(source.bind);
  }
  const newId = ({ id, kind }: MenuWidget) => (isSlug(id) && !widgetIn(template, id) ? id : uniqueWidgetId(template, kind));
  const { outer, unlinked } = insert(template, sources, { start: 0, newId, keepLinks: from === template.id, pages });
  return { added: outer, renamed, unlinked };
}

export function addWidget(template: MenuTemplate, kind: MenuWidgetKind, rect: Rect, pages: Pages = {}): MenuWidget {
  const widget: MenuWidget = {
    id: uniqueWidgetId(template, kind), kind,
    x: rect.x, y: rect.y, w: rect.w, h: rect.h, z: defaultZ(kind),
    ...clone(STARTING[kind]),
  };
  template.widgets.push(widget);
  regroup(template, [widget], "moved", pages);
  return widget;
}

/** Sets one side of the canvas and keeps every brick on it, groups as a whole if they fit. */
export function resizeCanvas(template: MenuTemplate, side: "width" | "height", raw: number, pages: Pages = {}): boolean {
  const value = clamp(Math.round(raw), 160, 2000);
  if (template.canvas[side] === value) return false;
  template.canvas[side] = value;
  const loose = outermost(template, template.widgets.map((w) => w.id));
  moveEach(template, loose.map((w) => [w, { dx: 0, dy: 0 }]), pages);
  template.widgets = template.widgets.map((w) => ({ ...w, ...clampRect(w, template.canvas) }));
  return true;
}

export type SliderField = "min" | "max" | "step" | "default";

/** What a slider uses for a value: its own, or the one an unset value stands for. */
export function sliderValue(widget: MenuWidget, field: SliderField): number {
  const own = widget[field];
  if (typeof own === "number") return own;
  if (field === "default") return widget.min ?? 0;
  return { min: 0, max: 100, step: 1 }[field];
}

/** Takes a slider value as typed, wrong or not: validation says what is wrong with it.
 *  A cleared box goes back to the unset value. */
export function setSliderValue(widget: MenuWidget, field: SliderField, text: string) {
  const value = Number(text);
  if (!text.trim() || !Number.isFinite(value)) delete widget[field];
  else widget[field] = value;
}

/** The options that got another name: those that changed between two that stayed, when there
 *  are as many new ones in that place. */
function renamedOptions(before: string[], after: string[]): Map<string, string> {
  const renamed = new Map<string, string>();
  let changed: string[] = [];
  let next = 0;
  for (const option of [...before, null]) {
    if (option !== null && !after.includes(option)) { changed.push(option); continue; }
    const end = option === null ? after.length : after.indexOf(option);
    const fresh = after.slice(next, end).filter((name) => !before.includes(name));
    if (fresh.length === changed.length) changed.forEach((name, at) => renamed.set(name, fresh[at]));
    changed = [];
    next = end + 1;
  }
  return renamed;
}

/** Takes one option per line. The default, pages, and conditions follow an option that got
 *  another name, which is returned. A default that is gone goes to the first option. */
export function setOptions(template: MenuTemplate, widget: MenuWidget, text: string): Map<string, string> {
  const options = text.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  if (!options.length) options.push(widget.kind === "tabs" ? "Page 1" : "Option 1");
  const renamed = renamedOptions(widget.options ?? [], options);
  widget.options = options;
  const value = widget.default;
  if (widget.kind === "multi_select") {
    if (Array.isArray(value)) widget.default = value.map((name) => renamed.get(name) ?? name).filter((name) => options.includes(name));
  } else {
    const name = typeof value === "string" ? renamed.get(value) ?? value : "";
    widget.default = options.includes(name) ? name : options[0];
  }
  if (widgetIn(template, widget.id) === widget) relinkOptions(template, widget.id, renamed);
  return renamed;
}

/** Sets the key a keybind starts with. An older template's `default` no longer counts, so it goes. */
export function setKey(widget: MenuWidget, key: string) {
  widget.key = key;
  delete widget.default;
}

// ----- the open template -----

/** Which template something was read from, and how far its editing had come. */
export interface EditTag { id: string; revision: number; }

/** The open template with its undo history. Work that finishes later, such as an AI reply
 *  or a save, holds a tag and asks with it whether the template is still what it was. */
export class MenuDocument {
  template: MenuTemplate | null = null;
  dirty = false;
  // Never reset, so a tag from one template cannot match a later one with the same id.
  private revision = 0;
  private undoStack: MenuTemplate[] = [];
  private redoStack: MenuTemplate[] = [];

  get canUndo() { return this.undoStack.length > 0; }
  get canRedo() { return this.redoStack.length > 0; }

  /** Opens a copy of a template, or nothing, and forgets the history of the last one. */
  open(template: MenuTemplate | null, dirty = false) {
    this.template = template && clone(template);
    // Templates drawn by hand or by the AI helper seldom say which bricks a group holds.
    if (this.template) regroup(this.template, this.template.widgets, "opened");
    this.dirty = dirty;
    this.revision += 1;
    this.undoStack = [];
    this.redoStack = [];
  }

  /** Counts an edit made in place, such as a letter typed or a step of a drag. */
  touch() {
    this.dirty = true;
    this.revision += 1;
  }

  /** Makes everything since `before` one undoable edit. */
  commit(before: MenuTemplate) {
    this.undoStack.push(before);
    if (this.undoStack.length > MAX_UNDO) this.undoStack.shift();
    this.redoStack = [];
    this.touch();
  }

  /** Drops an edit that was never committed. */
  revert(before: MenuTemplate, dirty: boolean) {
    this.template = before;
    this.touch();
    this.dirty = dirty;
  }

  undo(): boolean { return this.step(this.undoStack, this.redoStack); }
  redo(): boolean { return this.step(this.redoStack, this.undoStack); }

  private step(from: MenuTemplate[], to: MenuTemplate[]): boolean {
    if (!this.template || !from.length) return false;
    to.push(clone(this.template));
    this.template = from.pop()!;
    this.touch();
    return true;
  }

  tag(): EditTag | null {
    return this.template && { id: this.template.id, revision: this.revision };
  }

  isCurrent(tag: EditTag | null): boolean {
    return !!tag && this.template?.id === tag.id && this.revision === tag.revision;
  }

  /** Takes the stored form of a template saved at `tag`. False, changing nothing, when it
   *  was edited or another was opened while it was being saved. A save someone asked for
   *  starts a new history; one made on the way to something else keeps it. */
  saved(stored: MenuTemplate, tag: EditTag, keepHistory = false): boolean {
    if (!this.isCurrent(tag)) return false;
    this.template = clone(stored);
    this.dirty = false;
    if (!keepHistory) {
      this.undoStack = [];
      this.redoStack = [];
    }
    return true;
  }

  /** Replaces the design with a generated one, as one undoable edit. The template keeps its
   *  name and id unless `rename` gives new ones, for one that was never saved. */
  applyGenerated(generated: MenuTemplate, rename?: { id: string; name: string }): boolean {
    if (!this.template) return false;
    const before = clone(this.template);
    const { canvas, style, widgets } = clone(generated);
    Object.assign(this.template, { canvas, style, widgets }, rename);
    regroup(this.template, this.template.widgets, "opened");
    this.commit(before);
    return true;
  }
}
