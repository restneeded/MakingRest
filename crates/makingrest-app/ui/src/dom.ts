// A very small DOM helper. h("div.card", {onclick}, child, "text") builds an element.
type Child = Node | string | number | null | undefined | false | Child[];
type Attrs = Record<string, any>;

export function h(spec: string, attrs?: Attrs | Child, ...children: Child[]): HTMLElement {
  const [tag, ...classes] = spec.split(".");
  const el = document.createElement(tag || "div");
  if (classes.length) el.className = classes.join(" ");
  if (attrs && (typeof attrs !== "object" || attrs instanceof Node || Array.isArray(attrs))) {
    children.unshift(attrs as Child);
  } else if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      if (v === undefined || v === null || v === false) continue;
      if (k.startsWith("on") && typeof v === "function") el.addEventListener(k.slice(2), v);
      else if (k === "class") el.className += (el.className ? " " : "") + v;
      else if (k === "value") (el as HTMLInputElement).value = v;
      else if (k === "checked") (el as HTMLInputElement).checked = !!v;
      else if (k === "html") el.innerHTML = v;
      else el.setAttribute(k, v === true ? "" : String(v));
    }
  }
  append(el, children);
  return el;
}

function append(el: HTMLElement, children: Child[]) {
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    if (Array.isArray(c)) append(el, c);
    else el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
}

/** Attributes for a row that is clicked as a whole, so the keyboard can reach and press it too. */
export function pressable(press: () => void): Attrs {
  return {
    tabindex: "0", onclick: press,
    onkeydown: (e: KeyboardEvent) => {
      // A button inside the row has its own keys.
      if (e.target !== e.currentTarget || (e.key !== "Enter" && e.key !== " ")) return;
      e.preventDefault();
      press();
    },
  };
}

/** Draws a list again. When one of its rows had the focus, the chosen row gets it. */
export function redrawRows(list: HTMLElement, draw: () => void) {
  const row = document.activeElement?.getAttribute("tabindex") === "0" && list.contains(document.activeElement);
  draw();
  if (row) list.querySelector<HTMLElement>(".on[tabindex]")?.focus({ preventScroll: true });
}

export function clear(el: HTMLElement, ...children: Child[]) {
  el.replaceChildren();
  append(el, children);
}

export function when(ms: number): string {
  if (!ms) return "";
  const d = new Date(ms);
  const today = new Date();
  const time = d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  if (d.toDateString() === today.toDateString()) return `Today ${time}`;
  return `${d.toLocaleDateString([], { month: "short", day: "numeric" })} ${time}`;
}

export function ago(ms: number): string {
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.round(s / 60)}m ago`;
  if (s < 86400) return `${Math.round(s / 3600)}h ago`;
  return `${Math.round(s / 86400)}d ago`;
}

export function duration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

export function short(text: string, max: number): string {
  const flat = (text || "").replace(/\s+/g, " ").trim();
  // The cut may fall inside a character made of two halves, such as an emoji.
  return flat.length > max ? flat.slice(0, max - 1).replace(/[\uD800-\uDBFF]$/, "") + "\u2026" : flat;
}

/** 12345 as 12.3k, 1234567 as 1.23M. */
export function count(n: number): string {
  if (n < 1000) return String(n);
  if (n < 1_000_000) return `${(n / 1000).toFixed(1).replace(/\.0$/, "")}k`;
  return `${(n / 1_000_000).toFixed(2).replace(/0$/, "")}M`;
}

/** Millionths of a dollar as text, as the command line shows it: `$0.42`, `$0.0012`. */
export function dollars(micros: number): string {
  const d = micros / 1e6;
  if (micros === 0) return "$0.00";
  return `$${d.toFixed(d >= 1 ? 2 : d >= 0.01 ? 3 : 4)}`;
}

/** What calls cost, or null when none had a known cost. `at least` when some did not. */
export function costText(t: { requests: number; cost_micros?: number; unpriced?: number }): string | null {
  const unpriced = t.unpriced ?? t.requests;
  if (!t.requests || unpriced >= t.requests) return null;
  const money = dollars(t.cost_micros ?? 0);
  return unpriced > 0 ? `at least ${money}` : money;
}

/** A status in its color. `label` is what it says when that is more than the status name. */
export function status(text: string, label?: string): HTMLElement {
  const cls = text.replace(/[^a-z_]/g, "");
  return h(`span.status.${cls || "unknown"}`, label ?? text.replace(/_/g, " "));
}

let toastTimer = 0;
export function toast(message: string, isError = false) {
  document.querySelector(".toast")?.remove();
  const el = h(isError ? "div.toast.err" : "div.toast", message);
  document.body.append(el);
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => el.remove(), isError ? 7000 : 3500);
}

export function errorText(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e);
}

/** Text size and spacing, as Settings, Display chose them: factors of the stylesheet's
 *  one type scale and one spacing scale. */
export function applyDisplay() {
  const style = document.documentElement.style;
  style.setProperty("--text", localStorage.getItem("text-size") || "1");
  style.setProperty("--space", localStorage.getItem("spacing") || "1");
}
