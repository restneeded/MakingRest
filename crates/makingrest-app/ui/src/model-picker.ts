// The model picker. It lists every model each provider with a key offers, grouped by
// provider, with a search box and a way to type a model ID that is not listed.
import { api, ProviderModels, Provider } from "./api";
import { h, clear, errorText } from "./dom";
import { CLAUDE, choices, describe, label } from "./models";

export interface PickerOptions {
  /** The chosen spec, or empty for the first row. */
  value: string;
  /** Text for the empty choice, or nothing when a model is required. */
  emptyLabel?: () => string;
  providers: () => Provider[];
  suggestions: () => string[];
  /** Specs to show as suggested even when no provider lists them. */
  extra?: () => (string | null | undefined)[];
  onChange: (spec: string) => void;
  /** Called when the list closes, picked from or not. */
  onClose?: () => void;
}

export interface Picker {
  el: HTMLElement;
  /** Redraw the closed button, for example after the defaults change. */
  update(): void;
  set(value: string): void;
  /** Whether the list is open, so the page can hold off redrawing around it. */
  isOpen(): boolean;
}

const GROUP_SHOWN = 120;
/** The tallest the list of models gets, the room between the popup and its button, and the
 *  room it leaves at the edges of the page. */
const LIST_HEIGHT = 360;
const GAP = 6;
const EDGE = 8;

function matches(query: string, ...fields: (string | null | undefined)[]): boolean {
  const hay = fields.filter(Boolean).join(" ").toLowerCase();
  return query.split(/\s+/).filter(Boolean).every((t) => hay.includes(t));
}

export function modelPicker(opts: PickerOptions): Picker {
  let value = opts.value;
  let open = false;
  let loading = false;
  let catalog: ProviderModels[] | null = null;
  let loadError = "";
  const expanded = new Set<string>();

  const wrap = h("div.picker");
  const button = h("button.picker-btn", { type: "button", onclick: () => (open ? close() : show()) });
  const pop = h("div.picker-pop");
  pop.hidden = true;
  const search = h("input", { type: "text", placeholder: "Search every model, or type provider:model", spellcheck: "false" }) as HTMLInputElement;
  const refresh = h("button.btn.btn-quiet", { type: "button", onclick: () => load(true) }, "Refresh");
  const list = h("div.picker-list", { style: `max-height:${LIST_HEIGHT}px` });
  const bar = h("div.picker-bar", search, refresh);
  const foot = h("div.picker-foot", "Not listed? Type provider:model, such as openrouter:vendor/name, then press Enter.");
  pop.append(bar, list, foot);
  wrap.append(button, pop);

  function pick(spec: string) {
    value = spec;
    opts.onChange(spec);
    close();
    button.focus();
  }

  function drawButton() {
    const text = value
      ? label(describe(value, opts.providers()), opts.providers())
      : opts.emptyLabel?.() ?? "Choose a model";
    button.title = text;
    clear(button, h("span.picker-text", text), h("span.picker-caret", "\u25BE"));
  }

  function row(spec: string, name: string, id: string | null, note: string | null): HTMLElement {
    return h(`button.picker-row${spec === value ? ".on" : ""}`, { type: "button", onclick: () => pick(spec) },
      h("span.t", name), id ? h("span.p", id) : null, note ? h("span.pill", note) : null);
  }

  function draw() {
    const q = search.value.trim().toLowerCase();
    const rows: HTMLElement[] = [];

    if (opts.emptyLabel && !q) {
      rows.push(h(`button.picker-row${value === "" ? ".on" : ""}`, { type: "button", onclick: () => pick("") }, h("span.t", opts.emptyLabel())));
    }

    // Suggested: the starting models, recent runs, and the current choice.
    const suggested = choices(opts.suggestions(), opts.providers(), [value, ...(opts.extra?.() ?? [])])
      .filter((c) => !q || matches(q, c.name, c.spec));
    if (suggested.length) {
      rows.push(h("div.picker-head", h("span", "Suggested")));
      for (const c of suggested) rows.push(row(c.spec, c.name, c.spec, c.note));
    }

    if (loading && !catalog) rows.push(h("div.picker-note", "Loading every model your providers offer"));
    if (loadError) rows.push(h("div.picker-note.err", loadError));

    let shown = 0;
    for (const group of catalog ?? []) {
      const hits = group.models.filter((m) => !q || matches(q, group.provider, group.about, m.id, m.name));
      const countText = q && hits.length !== group.models.length ? `${hits.length} of ${group.models.length}` : `${group.models.length}`;
      const filtering = q && !hits.length && !group.error && !group.note;
      if (filtering) continue;
      rows.push(h("div.picker-head", h("span", group.about), h("span.n", group.error ? "" : `${countText} models`)));
      if (group.error) rows.push(h("div.picker-note.err", group.error));
      if (group.note) rows.push(h("div.picker-note", group.note));
      const all = expanded.has(group.provider);
      for (const m of all ? hits : hits.slice(0, GROUP_SHOWN)) {
        rows.push(row(`${group.provider}:${m.id}`, m.name || m.id, m.name ? m.id : null, m.note));
        shown++;
      }
      if (!all && hits.length > GROUP_SHOWN) {
        rows.push(h("button.picker-more", { type: "button", onclick: () => { expanded.add(group.provider); draw(); } },
          `Show ${hits.length - GROUP_SHOWN} more from ${group.about}, or search to narrow them`));
      }
    }

    // A model that is not in any list: use what was typed.
    const typed = search.value.trim();
    if (typed) {
      const custom = customSpecs(typed);
      if (custom.length) {
        rows.push(h("div.picker-head", h("span", "Use what you typed")));
        for (const spec of custom) rows.push(row(spec, spec, null, "custom"));
      } else {
        rows.push(h("div.picker-note", "To use a model that is not listed, type its provider first, such as openrouter:vendor/name."));
      }
    }
    if (catalog && !catalog.length && !loading) {
      rows.push(h("div.picker-note", "No provider is ready yet. Add a key or set up Claude Code in Settings under Keys, or type provider:model above."));
    }
    if (q && !shown && !suggested.length && !typed.includes(":")) {
      rows.push(h("div.picker-note", "Nothing matches that search."));
    }
    // Drawing the rows again takes the focus out of them. Give it to the row now in its place.
    const at = [...list.children].indexOf(document.activeElement!);
    clear(list, rows);
    if (at < 0) return;
    (list.children[at] as HTMLElement | undefined)?.focus({ preventScroll: true });
    if (!list.contains(document.activeElement)) search.focus({ preventScroll: true });
  }

  /** Puts the popup on the side of the button with room for it, inside the page. The side
   *  goes by the tallest list, so the popup does not jump as the list loads or is searched. */
  function place() {
    const at = button.getBoundingClientRect();
    const above = at.top - GAP - EDGE;
    const below = innerHeight - at.bottom - GAP - EDGE;
    const tallest = bar.offsetHeight + LIST_HEIGHT + foot.offsetHeight + 2;
    const up = below < tallest && above > below;
    pop.classList.toggle("up", up);
    pop.style.maxHeight = `${Math.max(0, up ? above : below)}px`;

    pop.style.left = pop.style.right = pop.style.width = "";
    const page = wrap.closest(".main") ?? document.documentElement;
    const left = page.getBoundingClientRect().left + EDGE;
    const right = left + page.clientWidth - 2 * EDGE;
    const width = Math.min(pop.offsetWidth, right - left);
    const from = wrap.getBoundingClientRect().left;
    pop.style.left = `${Math.max(left, Math.min(from, right - width)) - from}px`;
    pop.style.right = "auto";
    pop.style.width = `${width}px`;
  }

  function resized() {
    button.scrollIntoView({ block: "nearest" });
    place();
  }

  /** Specs to offer for typed text: as is when it names a provider, otherwise each provider that is ready. */
  function customSpecs(text: string): string[] {
    const known = new Set(opts.providers().map((p) => p.name));
    const colon = text.indexOf(":");
    if (colon > 0 && known.has(text.slice(0, colon)) && text.slice(colon + 1).trim()) return [text];
    if (colon > 0 && !known.has(text.slice(0, colon))) return [];
    const ready = (catalog ?? []).map((g) => g.provider);
    const names = ready.length ? ready : opts.providers().filter((p) => p.key_source !== "missing" && p.name !== CLAUDE).map((p) => p.name);
    return names.map((n) => `${n}:${text}`);
  }

  async function load(force: boolean) {
    loading = true; loadError = "";
    if (force) catalog = null;
    draw();
    try {
      catalog = await api.catalog(force);
    } catch (e) {
      loadError = `Could not load the model lists. ${errorText(e)}`;
    }
    loading = false;
    if (open) draw();
  }

  function show() {
    open = true;
    pop.hidden = false;
    search.value = "";
    draw();
    place();
    search.focus({ preventScroll: true });
    if (!catalog) load(false);
    setTimeout(() => document.addEventListener("mousedown", away), 0);
    document.addEventListener("keydown", keys);
    window.addEventListener("resize", resized);
  }

  function close() {
    open = false;
    pop.hidden = true;
    document.removeEventListener("mousedown", away);
    document.removeEventListener("keydown", keys);
    window.removeEventListener("resize", resized);
    drawButton();
    opts.onClose?.();
  }

  function away(e: MouseEvent) {
    if (!wrap.contains(e.target as Node)) close();
  }

  function keys(e: KeyboardEvent) {
    if (e.key === "Escape") { close(); button.focus(); }
  }

  wrap.addEventListener("focusout", (e) => {
    if (!open || !e.relatedTarget || wrap.contains(e.relatedTarget as Node)) return;
    // Closing may draw the page around the list again, so let the focus arrive first.
    setTimeout(() => { if (open && !wrap.contains(document.activeElement)) close(); }, 0);
  });

  search.addEventListener("input", draw);
  search.addEventListener("keydown", (e) => {
    if (e.key !== "Enter") return;
    e.preventDefault();
    const typed = search.value.trim();
    const first = list.querySelector<HTMLButtonElement>(".picker-row");
    const custom = typed ? customSpecs(typed) : [];
    if (typed.includes(":") && custom.length === 1) pick(custom[0]);
    else first?.click();
  });

  drawButton();
  return {
    el: wrap,
    update: drawButton,
    set(v: string) { value = v; drawButton(); },
    isOpen: () => open,
  };
}
