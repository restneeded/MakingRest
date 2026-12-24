// The menu as someone would use it: what its controls hold while the builder previews it.
// It works on a copy and is never given the open document, so nothing done here can change
// the template, mark it unsaved, or reach its undo history. No page here, so Node's test
// runner covers it.
import type { MenuTemplate, MenuWidget } from "./api";
import { canonicalKey, captureKey, type KeyPress } from "./menu-keys.ts";
import { sliderRange, sliderText, snapSlider } from "./menu-layout.ts";
import { clamp } from "./menu-geometry.ts";
import { clone } from "./menu-model.ts";

export type ControlValue = boolean | number | string;

/** What a control holds when the menu opens. A button counts its presses. */
export function startValue(widget: MenuWidget): ControlValue | null {
  const own = widget.default;
  switch (widget.kind) {
    case "checkbox": return own === true;
    case "slider": return typeof own === "number" ? own : sliderRange(widget).min;
    case "keybind": return canonicalKey(widget.key ?? "") ?? widget.key ?? "";
    case "combo": return typeof own === "string" ? own : widget.options?.[0] ?? "";
    case "button": return 0;
    default: return null;
  }
}

export class MenuPreview {
  /** The combo whose list is open. */
  open: string | null = null;
  /** The keybind waiting for a key, and why the last key was not taken. */
  listening: string | null = null;
  message = "";
  private readonly widgets: MenuWidget[];
  private readonly values = new Map<string, ControlValue>();

  constructor(template: MenuTemplate) {
    this.widgets = clone(template.widgets);
    this.reset();
  }

  /** Puts every control back to how the menu opens. */
  reset() {
    this.dismiss();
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

  /** What each control holds, as text, in template order. */
  states(): { id: string; label: string; text: string }[] {
    return this.widgets.filter((w) => this.values.has(w.id)).map((widget) => {
      const value = this.values.get(widget.id)!;
      const text = typeof value === "boolean" ? (value ? "On" : "Off")
        : widget.kind === "button" ? `Pressed ${value} time${value === 1 ? "" : "s"}`
        : typeof value === "number" ? sliderText(widget, value)
        : widget.kind === "keybind" ? (widget.mode === "always" ? "Always on" : `${value || "None"} (${widget.mode ?? "hold"})`)
        : value || "None";
      return { id: widget.id, label: widget.label.trim() || widget.id, text };
    });
  }

  /** A click on a checkbox, button, combo, or keybind. */
  click(id: string) {
    const widget = this.widget(id);
    const wasOpen = this.open === id;
    const wasListening = this.listening === id;
    this.dismiss();
    if (widget?.kind === "checkbox") this.values.set(id, !this.values.get(id));
    else if (widget?.kind === "button") this.values.set(id, Number(this.values.get(id)) + 1);
    else if (widget?.kind === "combo" && !wasOpen) this.open = id;
    // A keybind that is always on has no key to change.
    else if (widget?.kind === "keybind" && widget.mode !== "always" && !wasListening) this.listening = id;
  }

  /** Moves a slider to the step nearest to `raw`. */
  slide(id: string, raw: number) {
    const widget = this.widget(id);
    if (widget?.kind !== "slider") return;
    this.dismiss();
    this.values.set(id, snapSlider(sliderRange(widget), raw));
  }

  /** Picks an entry of a combo's list and closes the list. */
  choose(id: string, option: string) {
    const widget = this.widget(id);
    if (widget?.kind !== "combo" || !widget.options?.includes(option)) return;
    this.values.set(id, option);
    this.dismiss();
  }

  /** A key pressed on the control that has the focus. False when it means nothing there. */
  press(id: string, press: KeyPress): boolean {
    const widget = this.widget(id);
    if (!widget) return false;
    if (this.listening === id) {
      const found = captureKey(press);
      if (found.kind === "waiting") {
        this.message = found.message;
        return true;
      }
      if (found.kind === "bound") this.values.set(id, found.key);
      this.dismiss();
      return true;
    }
    if (press.key === "Enter" || press.key === " ") {
      if (widget.kind === "slider") return false;
      if (!press.repeat) this.click(id);
      return true;
    }
    if (press.key === "Escape" && this.open === id) {
      this.dismiss();
      return true;
    }
    const by = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1 }[press.key] ?? 0;
    if (widget.kind === "slider") {
      const range = sliderRange(widget);
      if (press.key === "Home") this.slide(id, range.min);
      else if (press.key === "End") this.slide(id, range.max);
      else if (by) this.slide(id, Number(this.values.get(id)) + by * range.step);
      else return false;
      return true;
    }
    if (widget.kind === "combo" && by && widget.options?.length) {
      // Down goes to the next entry, as in the list.
      const next = press.key === "ArrowDown" || press.key === "ArrowRight" ? 1 : -1;
      const at = widget.options.indexOf(String(this.values.get(id)));
      this.values.set(id, widget.options[clamp(at + next, 0, widget.options.length - 1)]);
      return true;
    }
    return false;
  }

  private widget(id: string): MenuWidget | undefined { return this.widgets.find((w) => w.id === id); }
}
