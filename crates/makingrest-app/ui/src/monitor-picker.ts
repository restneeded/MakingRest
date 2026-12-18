// A picker for which monitor computer control uses, with an Identify button that
// flashes each monitor's number on its screen.
import { api, MonitorInfo } from "./api";
import { h, clear, errorText } from "./dom";

export function monitorName(m: MonitorInfo): string {
  const name = m.friendly_name || m.name.replace(/^\\\\\.\\/, "");
  return `Monitor ${m.index}${m.primary ? " (primary)" : ""}: ${name}, ${m.bounds.width}x${m.bounds.height}, ${Math.round(m.scale * 100)}%`;
}

export function keyOf(m: MonitorInfo): string {
  return m.id || m.name;
}

/// `includeDefault` adds "Use my default" for the per run override.
export function monitorPicker(includeDefault: boolean, get: () => string, set: (v: string) => void) {
  const select = h("select") as HTMLSelectElement;
  const note = h("div.hint");
  let monitors: MonitorInfo[] = [];

  function render() {
    const current = get();
    const options: HTMLElement[] = [];
    if (includeDefault) options.push(h("option", { value: "" }, "Use my default"));
    options.push(h("option", { value: "primary" }, "Primary monitor"));
    options.push(h("option", { value: "all" }, "All monitors"));
    for (const m of monitors) {
      if (m.primary) continue;
      options.push(h("option", { value: keyOf(m) }, monitorName(m)));
    }
    const known = ["", "primary", "all", ...monitors.map(keyOf)];
    if (!known.includes(current)) {
      options.push(h("option", { value: current }, "Saved monitor (not connected right now, so the primary is used)"));
    }
    clear(select, options);
    select.value = current;
    const count = monitors.length;
    note.textContent = count > 1
      ? `${count} monitors found. Screenshots and mouse and keyboard stay on the chosen one.`
      : "One monitor found. This only matters when you connect another.";
  }
  select.addEventListener("change", () => { set(select.value); });

  const identify = h("button.btn.btn-line", { onclick: async () => {
    identify.setAttribute("disabled", "");
    try { await api.identifyMonitors(); } catch (e) { note.textContent = errorText(e); }
    finally { identify.removeAttribute("disabled"); }
  } }, "Identify");

  api.monitors().then((m) => { monitors = m; render(); }).catch(() => { monitors = []; render(); });
  render();
  return { element: h("div.stack", { style: "gap:calc(8px * var(--space))" }, h("div.inline", select, identify), note), refresh: render };
}
