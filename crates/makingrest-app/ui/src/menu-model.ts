// The overlay menu being edited: its rules, its edits, and its undo history. No page here,
// so Node's test runner covers it. The rules are those of `MenuTemplate::diagnostics` in
// makingrest-wbcore, and both are tested against fixtures/menu/diagnostics.json.
import type { MenuStyle, MenuTemplate, MenuWidget, MenuWidgetKind } from "./api";
import { clamp, clampRect, type Rect } from "./menu-geometry.ts";
import { isBind, isReservedBind } from "./menu-binds.ts";
import { canonicalKey, MAX_KEY_NAME } from "./menu-keys.ts";

const SCHEMA = 1;
const MAX_UNDO = 50;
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
  if (kind !== "slider" && has("min") && has("max") && widget.max! <= widget.min!) {
    error("max", `widget \`${id}\` max (${widget.max}) must be greater than min (${widget.min})`);
  }
  if (options && !options.length) error("options", `widget \`${id}\` needs at least one option`);
  if (options?.some((option) => !option.trim())) error("options", `widget \`${id}\` has an empty combo option`);

  switch (kind) {
    case "checkbox":
      if (value !== undefined && typeof value !== "boolean") error("default", `checkbox \`${id}\` default must be true or false`);
      break;
    case "slider": {
      const min = widget.min ?? 0;
      const max = widget.max ?? 100;
      if (max <= min) error("max", `slider \`${id}\` max (${max}) must be greater than min (${min})`);
      else if (has("step") && widget.step! > max - min) {
        warning("step", `slider \`${id}\` step (${widget.step}) is larger than its whole range ${min}..${max}`);
      }
      if (value === undefined) break;
      if (typeof value !== "number") error("default", `slider \`${id}\` default must be a number`);
      // Against a backwards range every default is outside; only the range needs fixing.
      else if (max > min && (value < min || value > max)) {
        error("default", `slider \`${id}\` default ${value} is outside ${min}..${max}`);
      }
      break;
    }
    case "combo": {
      if (!options) { error("options", `combo \`${id}\` needs an options list`); break; }
      const twice = options.find((option, at) => options.indexOf(option) !== at);
      if (twice !== undefined) warning("options", `combo \`${id}\` lists \`${twice}\` more than once`);
      if (value === undefined) break;
      if (typeof value !== "string") error("default", `combo \`${id}\` default must be text`);
      else if (options.length && !options.includes(value)) error("default", `combo \`${id}\` default \`${value}\` is not one of its options`);
      break;
    }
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
};

// ----- edits -----

export function addWidget(template: MenuTemplate, kind: MenuWidgetKind, rect: Rect): MenuWidget {
  const widget: MenuWidget = {
    id: uniqueWidgetId(template, kind), kind,
    x: rect.x, y: rect.y, w: rect.w, h: rect.h, z: defaultZ(kind),
    ...clone(STARTING[kind]),
  };
  template.widgets.push(widget);
  return widget;
}

export function duplicateWidget(template: MenuTemplate, source: MenuWidget): MenuWidget {
  const copy = clone(source);
  copy.id = uniqueWidgetId(template, `${source.kind}-copy`);
  // Two bricks cannot share a member of the generated state.
  delete copy.bind;
  copy.x = clamp(source.x + 16, 0, Math.max(0, template.canvas.width - source.w));
  copy.y = clamp(source.y + 16, 0, Math.max(0, template.canvas.height - source.h));
  template.widgets.push(copy);
  return copy;
}

/** Sets one side of the canvas and keeps every brick on it. False when nothing changed. */
export function resizeCanvas(template: MenuTemplate, side: "width" | "height", raw: number): boolean {
  const value = clamp(Math.round(raw), 160, 2000);
  if (template.canvas[side] === value) return false;
  template.canvas[side] = value;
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

/** Takes one option per line and keeps the default on one of them. */
export function setOptions(widget: MenuWidget, text: string) {
  const options = text.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  if (!options.length) options.push("Option 1");
  widget.options = options;
  if (typeof widget.default !== "string" || !options.includes(widget.default)) widget.default = options[0];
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
    this.commit(before);
    return true;
  }
}
