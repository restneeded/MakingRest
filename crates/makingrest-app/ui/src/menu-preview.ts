// The menu as someone would use it: what its controls hold while the builder previews it.
// It works on a copy and is never given the open document, so nothing done here can change
// the template, mark it unsaved, or reach its undo history. No page here, so Node's test
// runner covers it.
import type { MenuCondition, MenuTemplate, MenuWidget } from "./api";
import { canonicalKey, captureKey, type KeyPress } from "./menu-keys.ts";
import { choiceText, isSlider, sliderRange, sliderText, snapSlider } from "./menu-layout.ts";
import { isControl, openPage, widgetIn } from "./menu-links.ts";
import { clamp } from "./menu-geometry.ts";
import { clone } from "./menu-model.ts";

/** A multi-select holds the options that are on. */
export type ControlValue = boolean | number | string | string[];

/** What a control holds when the menu opens, or the text of a status. A button counts its presses. */
export function startValue(widget: MenuWidget): ControlValue | null {
  const own = widget.default;
  switch (widget.kind) {
    case "checkbox": return own === true;
    case "slider":
    case "int_slider": return typeof own === "number" ? own : sliderRange(widget).min;
    case "keybind": return canonicalKey(widget.key ?? "") ?? widget.key ?? "";
    case "combo": return typeof own === "string" ? own : widget.options?.[0] ?? "";
    case "tabs": return openPage(widget) ?? "";
    case "multi_select": return (widget.options ?? []).filter((option) => Array.isArray(own) && own.includes(option));
    case "color_picker": return typeof own === "string" ? own : "#FFFFFF";
    case "status": return typeof own === "string" ? own : "";
    case "button": return 0;
    default: return null;
  }
}

export class MenuPreview {
  /** The combo or multi-select whose list is open, or the colour picker that is. */
  open: string | null = null;
  /** The option of an open multi-select that the keyboard is on. */
  cursor = 0;
  /** The keybind waiting for a key, and why the last key was not taken. */
  listening: string | null = null;
  message = "";
  /** Whether a game would be attached. */
  attached = false;
  private readonly template: MenuTemplate;
  private readonly widgets: MenuWidget[];
  private readonly values = new Map<string, ControlValue>();
  /** The keybinds that are on. No key is read here, so someone says so. */
  private readonly active = new Set<string>();

  constructor(template: MenuTemplate) {
    this.template = clone(template);
    this.widgets = this.template.widgets;
    this.reset();
  }

  /** Puts every control back to how the menu opens. */
  reset() {
    this.dismiss();
    this.active.clear();
    for (const widget of this.widgets) {
      const value = startValue(widget);
      if (value !== null) this.values.set(widget.id, value);
    }
  }

  /** Closes an open list and stops waiting for a key. */
  dismiss() {
    this.open = null;
    this.listening = null;
    this.message = "";
  }

  value(id: string): ControlValue | null { return this.values.get(id) ?? null; }

  // ----- pages and conditions -----
  // As the generated menu does it: a control that is hidden or disabled keeps its value, and
  // still counts for the conditions that ask about it.

  /** Whether a brick is on an open page and what it is shown for holds. */
  shown(id: string): boolean { return this.isShown(widgetIn(this.template, id), new Set()); }

  private isShown(widget: MenuWidget | undefined, seen: Set<MenuWidget>): boolean {
    // A page that is missing or goes round in a circle is a problem to mend, not to hide.
    if (!widget || seen.has(widget)) return true;
    seen.add(widget);
    const { page, visible_when: when } = widget;
    if (when && !this.holds(when)) return false;
    const tabs = page && widgetIn(this.template, page.tabs);
    if (!page || tabs?.kind !== "tabs" || !tabs.options?.includes(page.name)) return true;
    return this.values.get(tabs.id) === page.name && this.isShown(tabs, seen);
  }

  enabled(id: string): boolean {
    const when = widgetIn(this.template, id)?.enabled_when;
    return !when || this.holds(when);
  }

  private holds(when: MenuCondition): boolean {
    if (when.control == null) return this.attached === (when.attached !== false);
    const control = widgetIn(this.template, when.control);
    const value = this.values.get(when.control);
    switch (control?.kind) {
      case "checkbox": return value === (when.is !== false);
      case "keybind": return this.isActive(control) === (when.is !== false);
      case "multi_select": return typeof when.is === "string" ? (value as string[]).includes(when.is) : (value as string[]).length > 0;
      case "combo":
      case "tabs": return value === when.is;
      default: return true;
    }
  }

  private isActive({ id, mode }: MenuWidget) { return mode === "always" || this.active.has(id); }

  /** The keybinds that conditions ask about and that can be switched, and whether each is on. */
  switches(): { id: string; label: string; on: boolean }[] {
    const asked = new Set(this.widgets.flatMap((w) => [w.visible_when?.control, w.enabled_when?.control]));
    return this.widgets.filter((w) => w.kind === "keybind" && w.mode !== "always" && asked.has(w.id))
      .map(({ id, label }) => ({ id, label: label.trim() || id, on: this.active.has(id) }));
  }

  /** Has a keybind be on or off, as if its key was used. */
  setActive(id: string, on: boolean) {
    if (on) this.active.add(id);
    else this.active.delete(id);
    this.settle();
  }

  setAttached(on: boolean) {
    this.attached = on;
    this.settle();
  }

  private usable(id: string) { return this.shown(id) && this.enabled(id); }

  private set(id: string, value: ControlValue) {
    this.values.set(id, value);
    this.settle();
  }

  /** A list or a waiting keybind that is no longer there to be used ends. */
  private settle() {
    const busy = this.open ?? this.listening;
    if (busy !== null && !this.usable(busy)) this.dismiss();
  }

  /** What each control holds, as text, in template order. */
  states(): { id: string; label: string; text: string }[] {
    return this.widgets.filter((w) => isControl(w.kind)).map((widget) => {
      const value = this.values.get(widget.id)!;
      const text = typeof value === "boolean" ? (value ? "On" : "Off")
        : widget.kind === "button" ? `Pressed ${value} time${value === 1 ? "" : "s"}`
        : typeof value === "number" ? sliderText(widget, value)
        : Array.isArray(value) ? choiceText(widget.options ?? [], value)
        : widget.kind === "keybind" ? (widget.mode === "always" ? "Always on" : `${value || "None"} (${widget.mode ?? "hold"})`)
        : value || "None";
      const kept = !this.shown(widget.id) ? ", hidden" : !this.enabled(widget.id) ? ", disabled" : "";
      return { id: widget.id, label: widget.label.trim() || widget.id, text: text + kept };
    });
  }

  /** A click on a checkbox, button, combo, multi-select, colour picker, or keybind. */
  click(id: string) {
    const widget = this.widget(id);
    if (!this.usable(id)) return;
    const wasOpen = this.open === id;
    const wasListening = this.listening === id;
    this.dismiss();
    if (widget?.kind === "checkbox") this.set(id, !this.values.get(id));
    else if (widget?.kind === "button") this.set(id, Number(this.values.get(id)) + 1);
    else if (widget && ["combo", "multi_select", "color_picker"].includes(widget.kind) && !wasOpen) {
      this.open = id;
      this.cursor = 0;
    }
    // A keybind that is always on has no key to change.
    else if (widget?.kind === "keybind" && widget.mode !== "always" && !wasListening) this.listening = id;
  }

  /** Moves a slider to the step nearest to `raw`. */
  slide(id: string, raw: number) {
    const widget = this.widget(id);
    if (!widget || !isSlider(widget.kind) || !this.usable(id)) return;
    this.dismiss();
    this.set(id, snapSlider(sliderRange(widget), raw));
  }

  /** Picks an entry of a combo's list, which closes it, or a page of tabs. In a multi-select
   *  this switches the option, and its list stays open. */
  choose(id: string, option: string) {
    const widget = this.widget(id);
    if (!widget?.options?.includes(option) || !this.usable(id)) return;
    const value = this.values.get(id);
    if (Array.isArray(value)) {
      this.cursor = widget.options.indexOf(option);
      this.set(id, widget.options.filter((name) => value.includes(name) !== (name === option)));
    } else if (widget.kind === "combo" || widget.kind === "tabs") {
      this.dismiss();
      this.set(id, option);
    }
  }

  /** Takes a colour from an open picker, which stays open. */
  pick(id: string, color: string) {
    if (this.widget(id)?.kind === "color_picker" && this.usable(id)) this.set(id, color);
  }

  /** A key pressed on the control that has the focus. False when it means nothing there. */
  press(id: string, press: KeyPress): boolean {
    const widget = this.widget(id);
    if (!widget || !this.usable(id)) return false;
    if (this.listening === id) {
      const found = captureKey(press);
      if (found.kind === "waiting") {
        this.message = found.message;
        return true;
      }
      if (found.kind === "bound") this.set(id, found.key);
      this.dismiss();
      return true;
    }
    if (press.key === "Enter" || press.key === " ") {
      if (isSlider(widget.kind)) return false;
      if (widget.kind === "multi_select" && this.open === id) {
        if (!press.repeat) this.choose(id, widget.options?.[this.cursor] ?? "");
        return true;
      }
      if (!press.repeat) this.click(id);
      return true;
    }
    if (press.key === "Escape" && this.open === id) {
      this.dismiss();
      return true;
    }
    const by = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1 }[press.key] ?? 0;
    if (isSlider(widget.kind)) {
      const range = sliderRange(widget);
      if (press.key === "Home") this.slide(id, range.min);
      else if (press.key === "End") this.slide(id, range.max);
      else if (by) this.slide(id, Number(this.values.get(id)) + by * range.step);
      else return false;
      return true;
    }
    // Down goes to the next entry, as in the list.
    const next = press.key === "ArrowDown" || press.key === "ArrowRight" ? 1 : -1;
    if (widget.kind === "multi_select" && by && this.open === id) {
      this.cursor = clamp(this.cursor + next, 0, Math.max(0, (widget.options?.length ?? 0) - 1));
      return true;
    }
    if ((widget.kind === "combo" || widget.kind === "tabs") && by && widget.options?.length) {
      const at = widget.options.indexOf(String(this.values.get(id)));
      this.set(id, widget.options[clamp(at + next, 0, widget.options.length - 1)]);
      return true;
    }
    return false;
  }

  private widget(id: string): MenuWidget | undefined { return this.widgets.find((w) => w.id === id); }
}
