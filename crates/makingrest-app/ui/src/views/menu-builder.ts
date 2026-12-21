import { api, MenuAlign, MenuStyle, MenuTemplate, MenuWidget, MenuWidgetKind } from "../api";
import { clear, errorText, h, toast } from "../dom";
import {
  applyMove,
  applyResize,
  clamp,
  clampRect,
  dropRectAt,
  type Handle,
  type Rect,
} from "../menu-geometry";
import type { App } from "../main";
import { menuAiPane } from "./menu-ai";

// A website-builder style menu builder: templates and bricks on the left, a live canvas in
// the middle, and an inspector on the right. Pointer events drive drag, move, and resize so
// the same interactions work inside WebView2.

interface BrickDef {
  kind: MenuWidgetKind;
  label: string;
  glyph: string;
  hint: string;
  w: number;
  h: number;
}

const BRICKS: BrickDef[] = [
  { kind: "panel", label: "Panel", glyph: "\u25ad", hint: "Background card", w: 220, h: 120 },
  { kind: "group", label: "Group", glyph: "\u25a3", hint: "Titled section", w: 240, h: 150 },
  { kind: "label", label: "Label", glyph: "T", hint: "Static text", w: 160, h: 28 },
  { kind: "checkbox", label: "Checkbox", glyph: "\u2611", hint: "On / off toggle", w: 190, h: 28 },
  { kind: "slider", label: "Slider", glyph: "\u2500\u25cf", hint: "Number slider", w: 230, h: 36 },
  { kind: "keybind", label: "Keybind", glyph: "\u2328", hint: "Key field", w: 190, h: 32 },
  { kind: "combo", label: "Combo", glyph: "\u25be", hint: "Dropdown list", w: 200, h: 36 },
  { kind: "button", label: "Button", glyph: "\u2b1a", hint: "Clickable button", w: 124, h: 32 },
  { kind: "separator", label: "Separator", glyph: "\u2014", hint: "Horizontal rule", w: 240, h: 8 },
];

const HANDLES: Handle[] = ["nw", "n", "ne", "e", "se", "s", "sw", "w"];
const MAX_UNDO = 50;
const DEFAULT_STYLE: MenuStyle = {
  background: "#0E0E10", panel: "#17171A", text: "#F2F2F0", accent: "#D7C7A3", radius: 6, opacity: 0.94,
};

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

function slugify(name: string): string {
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
  out = out.replace(/^-+|-+$/g, "");
  return out || "menu";
}

function defaultZ(kind: MenuWidgetKind): number {
  if (kind === "panel") return 0;
  if (kind === "group") return 1;
  if (kind === "separator") return 2;
  return 3;
}

function styleColor(hex: string, alpha = 1): string {
  const m = /^#?([0-9a-fA-F]{6})([0-9a-fA-F]{2})?$/.exec(hex);
  if (!m) return hex;
  const value = m[1];
  const a = m[2] ? parseInt(m[2], 16) / 255 : 1;
  return `rgba(${parseInt(value.slice(0, 2), 16)}, ${parseInt(value.slice(2, 4), 16)}, ${parseInt(value.slice(4, 6), 16)}, ${(a * alpha).toFixed(3)})`;
}

function color6(hex: string): string {
  const m = /^#?([0-9a-fA-F]{6})/.exec(hex);
  return m ? `#${m[1].toLowerCase()}` : "#000000";
}

function isHexColor(text: string): boolean {
  return /^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$/.test(text.trim());
}

function kindTitle(kind: MenuWidgetKind): string {
  return kind.charAt(0).toUpperCase() + kind.slice(1);
}

function blankTemplate(id: string, name: string): MenuTemplate {
  return {
    schema: 1, id, name,
    canvas: { width: 460, height: 560 },
    style: { ...DEFAULT_STYLE },
    widgets: [],
  };
}

export function menuBuilderView(app: App): HTMLElement {
  let templates: MenuTemplate[] = [];
  let template: MenuTemplate | null = null;
  let selectedWidgetId: string | null = null;
  let dirty = false;
  let preview = false;
  let snap = true;
  let zoom = 1;
  let undoStack: MenuTemplate[] = [];
  let redoStack: MenuTemplate[] = [];
  let loading = true;
  let loadError: string | null = null;
  let statusText = "";
  let statusIsError = false;
  let cancelDrag: (() => void) | null = null;
  let suppressPaletteClick = false;
  let activePanel: "inspector" | "ai" = "inspector";

  const templateListEl = h("div.mb-template-list");
  const paletteEl = h("div.mb-palette");
  const toolbarEl = h("div.mb-toolbar");
  const workspaceEl = h("div.mb-workspace");
  const inspectorHintEl = h("span.hint.mb-inspector-hint", "Select a brick");
  const inspectorEl = h("div.mb-inspector-body");
  const inspectorPaneEl = h("div.mb-panel-pane.mb-inspector-pane",
    h("div.mb-inspector-meta", inspectorHintEl),
    inspectorEl);
  let canvasEl: HTMLElement | null = null;
  let stageEl: HTMLElement | null = null;
  let statusEl: HTMLElement | null = null;

  function applyAiTemplate(generated: MenuTemplate) {
    if (!template) return;
    const isNew = !templates.some((t) => t.id === template!.id);
    const before = clone(template);
    template.canvas = clone(generated.canvas);
    template.style = clone(generated.style);
    template.widgets = clone(generated.widgets);
    if (isNew) {
      const suggested = generated.name.trim() || "AI menu";
      template.name = suggested;
      template.id = uniqueTemplateId(suggested);
    }
    selectedWidgetId = null;
    preview = false;
    pushUndo(before);
    renderAll();
  }

  const aiPane = menuAiPane({
    app,
    currentTemplate: () => template,
    applyTemplate: applyAiTemplate,
  });
  const aiPaneEl = h("div.mb-panel-pane.mb-ai-pane", aiPane.el);
  aiPaneEl.hidden = true;
  const inspectorTab = h("button.mb-panel-tab.on", {
    type: "button",
    role: "tab",
    "aria-selected": "true",
  }, "Inspector");
  const aiTab = h("button.mb-panel-tab", {
    type: "button",
    role: "tab",
    "aria-selected": "false",
  }, "AI helper");
  const panelTabs = h("div.mb-panel-tabs", { role: "tablist" }, inspectorTab, aiTab);
  const shellEl = h("div.mb-shell",
    h("aside.mb-side",
      h("div.mb-side-head",
        h("div.label", "Templates"),
        h("button.btn.btn-quiet.btn-small", { type: "button", onclick: newTemplate }, "+ New")),
      templateListEl,
      h("div.mb-side-head.mb-bricks-head",
        h("div.label", "Bricks"),
        h("span.hint", "Drag or click")),
      paletteEl),
    h("section.mb-center",
      toolbarEl,
      workspaceEl),
    h("aside.mb-side.mb-inspector",
      panelTabs,
      inspectorPaneEl,
      aiPaneEl));

  function showPanel(panel: "inspector" | "ai") {
    activePanel = panel;
    inspectorTab.classList.toggle("on", panel === "inspector");
    aiTab.classList.toggle("on", panel === "ai");
    inspectorTab.setAttribute("aria-selected", String(panel === "inspector"));
    aiTab.setAttribute("aria-selected", String(panel === "ai"));
    inspectorPaneEl.hidden = panel !== "inspector";
    aiPaneEl.hidden = panel !== "ai";
    shellEl.classList.toggle("ai-open", panel === "ai");
    if (panel === "ai") aiPane.refresh();
    else renderInspector();
  }
  inspectorTab.addEventListener("click", () => showPanel("inspector"));
  aiTab.addEventListener("click", () => showPanel("ai"));

  const page = h("div.page.wide.menu-page",
    h("header.head",
      h("div",
        h("div.label", "Menu builder"),
        h("h1", "Design the ", h("em", "overlay menu")),
        h("p.lede", "Drag bricks onto the canvas, move and resize them like a website builder, then save the template to pick when you start a cheat.")),
      h("div.head-actions",
        h("button.btn.btn-line", { type: "button", onclick: () => app.go({ view: "new" }) }, "Back to New run"))),
    shellEl);

  const listedTemplates = (): MenuTemplate[] => {
    if (!template) return templates;
    if (templates.some((t) => t.id === template!.id)) {
      return templates.map((t) => (t.id === template!.id ? template! : t));
    }
    return [template, ...templates];
  };

  function setError(message: string) {
    statusText = message;
    statusIsError = true;
    if (statusEl) {
      statusEl.textContent = message;
      statusEl.className = "mb-status err";
      statusEl.title = message;
    }
  }

  function updateStatus() {
    if (!statusEl) return;
    if (statusText) {
      statusEl.textContent = statusText;
      statusEl.className = statusIsError ? "mb-status err" : "mb-status";
      statusEl.title = statusText;
    } else {
      statusEl.textContent = dirty ? "Unsaved changes" : "All changes saved";
      statusEl.className = dirty ? "mb-status dirty" : "mb-status";
      statusEl.title = "";
    }
  }

  function markDirty() {
    dirty = true;
    statusText = "";
    statusIsError = false;
    updateStatus();
  }

  function pushUndo(before: MenuTemplate) {
    undoStack.push(before);
    if (undoStack.length > MAX_UNDO) undoStack.shift();
    redoStack = [];
    dirty = true;
    statusText = "";
    statusIsError = false;
  }

  function uniqueWidgetId(base: string): string {
    const safe = slugify(base).slice(0, 48) || "brick";
    let n = 1;
    let id = `${safe}-${n}`;
    while (template?.widgets.some((w) => w.id === id)) {
      n += 1;
      id = `${safe}-${n}`;
    }
    return id;
  }

  function uniqueTemplateId(name: string): string {
    const base = slugify(name).slice(0, 52);
    let n = 1;
    let id = base;
    while (templates.some((t) => t.id === id)) {
      n += 1;
      id = `${base}-${n}`;
    }
    return id;
  }

  function uniqueTemplateName(base: string): string {
    const names = new Set(templates.map((t) => t.name.toLowerCase()));
    let name = base;
    let n = 2;
    while (names.has(name.toLowerCase())) {
      name = `${base} ${n}`;
      n += 1;
    }
    return name;
  }

  async function loadTemplates(preferId?: string) {
    loading = true;
    loadError = null;
    renderAll();
    try {
      templates = await api.menuTemplates();
      const wanted = preferId || template?.id;
      const picked = templates.find((t) => t.id === wanted) || templates[0];
      template = picked ? clone(picked) : blankTemplate("menu", "Untitled menu");
      selectedWidgetId = null;
      dirty = false;
      preview = false;
      undoStack = [];
      redoStack = [];
      statusText = "";
      statusIsError = false;
      zoom = 1;
    } catch (e) {
      loadError = errorText(e);
      templates = [];
      template = null;
    }
    loading = false;
    renderAll();
    if (activePanel === "ai") aiPane.refresh();
  }

  function selectTemplate(id: string) {
    if (!template || template.id === id) return;
    if (dirty && !confirm("Discard unsaved changes to this menu?")) return;
    const next = templates.find((t) => t.id === id);
    if (!next) return;
    template = clone(next);
    selectedWidgetId = null;
    dirty = false;
    preview = false;
    statusText = "";
    statusIsError = false;
    undoStack = [];
    redoStack = [];
    renderAll();
  }

  function newTemplate() {
    if (dirty && !confirm("Discard unsaved changes to this menu?")) return;
    const name = uniqueTemplateName("Untitled menu");
    const id = uniqueTemplateId(name);
    template = blankTemplate(id, name);
    selectedWidgetId = null;
    dirty = true;
    preview = false;
    statusText = "";
    statusIsError = false;
    undoStack = [];
    redoStack = [];
    zoom = 1;
    renderAll();
  }

  async function persist(showToast = true): Promise<boolean> {
    if (!template) return false;
    try {
      const saved = await api.menuTemplateSave(clone(template));
      template = clone(saved);
      templates = templates.some((t) => t.id === saved.id)
        ? templates.map((t) => (t.id === saved.id ? clone(saved) : t))
        : [...templates, clone(saved)];
      dirty = false;
      undoStack = [];
      redoStack = [];
      statusText = "Saved";
      statusIsError = false;
      if (showToast) toast(`Saved ${saved.name}`);
      renderAll();
      return true;
    } catch (e) {
      setError(errorText(e));
      toast(errorText(e), true);
      renderInspector();
      return false;
    }
  }

  async function duplicateTemplate() {
    if (!template) return;
    const wasDirty = dirty;
    if (dirty && !(await persist(false))) return;
    try {
      const copy = await api.menuTemplateDuplicate(template.id, `${template.name} copy`);
      templates = await api.menuTemplates();
      template = clone(copy);
      selectedWidgetId = null;
      dirty = false;
      preview = false;
      undoStack = [];
      redoStack = [];
      statusText = "Duplicated";
      statusIsError = false;
      renderAll();
      toast(`Created ${copy.name}`);
    } catch (e) {
      if (wasDirty) renderAll();
      setError(errorText(e));
      toast(errorText(e), true);
    }
  }

  async function deleteTemplate() {
    if (!template) return;
    if (template.id === "default") {
      toast("The built-in default cannot be deleted. Duplicate it first.", true);
      return;
    }
    if (!confirm(`Delete menu template "${template.name}"? This cannot be undone.`)) return;
    const exists = templates.some((t) => t.id === template!.id);
    if (!exists) {
      const fallback = templates.find((t) => t.id === "default") || templates[0];
      template = fallback ? clone(fallback) : blankTemplate("menu", "Untitled menu");
      dirty = false;
      selectedWidgetId = null;
      undoStack = [];
      redoStack = [];
      statusText = "";
      renderAll();
      return;
    }
    try {
      await api.menuTemplateDelete(template.id);
      templates = templates.filter((t) => t.id !== template!.id);
      const picked = templates.find((t) => t.id === "default") || templates[0];
      template = picked ? clone(picked) : blankTemplate("menu", "Untitled menu");
      selectedWidgetId = null;
      dirty = false;
      preview = false;
      undoStack = [];
      redoStack = [];
      statusText = "";
      statusIsError = false;
      renderAll();
      toast("Menu template deleted");
    } catch (e) {
      setError(errorText(e));
      toast(errorText(e), true);
    }
  }

  function undo() {
    if (!template || !undoStack.length) return;
    redoStack.push(clone(template));
    template = undoStack.pop()!;
    if (selectedWidgetId && !template.widgets.some((w) => w.id === selectedWidgetId)) selectedWidgetId = null;
    dirty = true;
    statusText = "";
    statusIsError = false;
    preview = false;
    renderAll();
  }

  function redo() {
    if (!template || !redoStack.length) return;
    undoStack.push(clone(template));
    template = redoStack.pop()!;
    if (selectedWidgetId && !template.widgets.some((w) => w.id === selectedWidgetId)) selectedWidgetId = null;
    dirty = true;
    statusText = "";
    statusIsError = false;
    preview = false;
    renderAll();
  }

  function widgetById(id: string | null): MenuWidget | null {
    return id ? template?.widgets.find((w) => w.id === id) || null : null;
  }

  function selectWidget(id: string | null) {
    selectedWidgetId = id;
    renderCanvas();
    renderInspector();
  }

  function makeWidget(def: BrickDef, rect: Rect): MenuWidget {
    const id = uniqueWidgetId(def.kind);
    const widget: MenuWidget = {
      id, kind: def.kind, label: def.label,
      x: rect.x, y: rect.y, w: rect.w, h: rect.h,
      z: defaultZ(def.kind),
    };
    switch (def.kind) {
      case "label": widget.label = "Label text"; break;
      case "checkbox": widget.label = "Enable option"; widget.default = true; break;
      case "slider": widget.label = "Amount"; widget.default = 5; widget.min = 0; widget.max = 10; widget.step = 1; break;
      case "keybind": widget.label = "Toggle key"; widget.key = "F1"; break;
      case "combo": widget.label = "Choice"; widget.options = ["Option 1", "Option 2"]; widget.default = "Option 1"; break;
      case "button": widget.label = "Button"; widget.align = "center"; break;
      case "group": widget.label = "Group"; break;
      case "panel": widget.label = ""; break;
      case "separator": widget.label = ""; break;
    }
    return widget;
  }

  function addWidget(def: BrickDef, x: number, y: number) {
    if (!template || preview) return;
    const before = clone(template);
    const rect = dropRectAt(x, y, Math.min(def.w, template.canvas.width), Math.min(def.h, template.canvas.height), template.canvas, snap);
    const widget = makeWidget(def, rect);
    template.widgets.push(widget);
    selectedWidgetId = widget.id;
    pushUndo(before);
    preview = false;
    renderCanvas();
    renderInspector();
    renderToolbar();
    renderTemplateList();
  }

  function pointInCanvas(clientX: number, clientY: number): { x: number; y: number } | null {
    if (!canvasEl || !template) return null;
    const rect = canvasEl.getBoundingClientRect();
    if (!rect.width || !rect.height) return null;
    const x = ((clientX - rect.left) * template.canvas.width) / rect.width;
    const y = ((clientY - rect.top) * template.canvas.height) / rect.height;
    if (x < 0 || y < 0 || x > template.canvas.width || y > template.canvas.height) return null;
    return { x, y };
  }

  function canvasPoint(ev: PointerEvent): { x: number; y: number } | null {
    return pointInCanvas(ev.clientX, ev.clientY);
  }

  function startPaletteDrag(ev: PointerEvent, def: BrickDef) {
    if (!template || preview) return;
    ev.preventDefault();
    const ghost = h("div.mb-ghost", h("span.mb-ghost-glyph", def.glyph), h("span", def.label), h("span.mb-ghost-size", `${def.w} \u00d7 ${def.h}`));
    document.body.append(ghost);
    const moveGhost = (e: PointerEvent) => {
      ghost.style.left = `${e.clientX + 14}px`;
      ghost.style.top = `${e.clientY + 14}px`;
      const over = pointInCanvas(e.clientX, e.clientY);
      canvasEl?.classList.toggle("drop-target", !!over);
    };
    moveGhost(ev);
    let moved = false;
    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      ghost.remove();
      canvasEl?.classList.remove("drop-target");
      suppressPaletteClick = true;
      window.setTimeout(() => { suppressPaletteClick = false; }, 0);
    };
    const onMove = (e: PointerEvent) => {
      moved = true;
      moveGhost(e);
    };
    const onUp = (e: PointerEvent) => {
      cleanup();
      const point = pointInCanvas(e.clientX, e.clientY);
      if (point) {
        addWidget(def, point.x, point.y);
      } else if (!moved) {
        addWidget(def, template!.canvas.width / 2, template!.canvas.height / 2);
      }
    };
    const onCancel = () => cleanup();
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
  }

  function addWidgetByClick(def: BrickDef) {
    if (suppressPaletteClick || !template || preview) return;
    const n = template.widgets.length;
    const offset = (n % 6) * 18;
    addWidget(def, template.canvas.width / 2 + offset - 40, template.canvas.height / 2 + offset - 60);
  }

  function beginDrag(ev: PointerEvent, widget: MenuWidget, handle: Handle | null) {
    if (!template || preview || ev.button !== 0) return;
    ev.stopPropagation();
    ev.preventDefault();
    if (!canvasEl) return;
    canvasEl.focus({ preventScroll: true });
    if (selectedWidgetId !== widget.id) {
      selectedWidgetId = widget.id;
      renderInspector();
      renderCanvas();
    }
    const rect = canvasEl.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    const startPoint = {
      x: ((ev.clientX - rect.left) * template.canvas.width) / rect.width,
      y: ((ev.clientY - rect.top) * template.canvas.height) / rect.height,
    };
    const before = clone(template);
    const beforeDirty = dirty;
    const start: Rect = { x: widget.x, y: widget.y, w: widget.w, h: widget.h };
    let changed = false;
    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      cancelDrag = null;
    };
    const onMove = (e: PointerEvent) => {
      if (!template) return;
      const now = canvasPoint(e);
      if (!now) return;
      const dx = now.x - startPoint.x;
      const dy = now.y - startPoint.y;
      if (Math.abs(dx) < 0.01 && Math.abs(dy) < 0.01 && !changed) return;
      const next = handle
        ? applyResize(start, handle, dx, dy, template.canvas, { snap, keepAspect: e.shiftKey && handle.length === 2 })
        : applyMove(start, dx, dy, template.canvas, snap);
      const target = template.widgets.find((w) => w.id === widget.id);
      if (!target) return;
      target.x = next.x;
      target.y = next.y;
      target.w = next.w;
      target.h = next.h;
      changed = true;
      dirty = true;
      statusText = "";
      statusIsError = false;
      updateStatus();
      renderCanvas();
    };
    const onUp = () => {
      cleanup();
      if (changed) pushUndo(before);
      else dirty = beforeDirty;
      preview = false;
      renderCanvas();
      renderInspector();
      renderToolbar();
      renderTemplateList();
    };
    const onCancel = () => {
      cleanup();
      if (template && changed) template = before;
      dirty = beforeDirty;
      renderCanvas();
      renderInspector();
      renderToolbar();
    };
    cancelDrag = onCancel;
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
  }

  function duplicateSelectedWidget() {
    if (!template || !selectedWidgetId) return;
    const source = widgetById(selectedWidgetId);
    if (!source) return;
    const before = clone(template);
    const copy = clone(source);
    copy.id = uniqueWidgetId(`${source.kind}-copy`);
    copy.x = clamp(source.x + 16, 0, Math.max(0, template.canvas.width - source.w));
    copy.y = clamp(source.y + 16, 0, Math.max(0, template.canvas.height - source.h));
    template.widgets.push(copy);
    selectedWidgetId = copy.id;
    pushUndo(before);
    preview = false;
    renderCanvas();
    renderInspector();
    renderToolbar();
    renderTemplateList();
  }

  function removeSelectedWidget() {
    if (!template || !selectedWidgetId) return;
    const before = clone(template);
    template.widgets = template.widgets.filter((w) => w.id !== selectedWidgetId);
    selectedWidgetId = null;
    pushUndo(before);
    preview = false;
    renderCanvas();
    renderInspector();
    renderToolbar();
    renderTemplateList();
  }

  function changeZ(delta: number) {
    if (!template) return;
    const widget = widgetById(selectedWidgetId);
    if (!widget) return;
    const before = clone(template);
    widget.z = clamp((widget.z ?? defaultZ(widget.kind)) + delta, -100, 100);
    pushUndo(before);
    renderCanvas();
    renderInspector();
    renderToolbar();
  }

  function nudgeSelected(dx: number, dy: number) {
    if (!template) return;
    const widget = widgetById(selectedWidgetId);
    if (!widget) return;
    const before = clone(template);
    const next = applyMove(widget, dx, dy, template.canvas, false);
    if (next.x === widget.x && next.y === widget.y) return;
    widget.x = next.x;
    widget.y = next.y;
    pushUndo(before);
    renderCanvas();
    renderInspector();
    renderToolbar();
  }

  // ----- canvas -----

  function renderCanvas() {
    if (!canvasEl || !stageEl || !template) return;
    const canvas = template.canvas;
    canvasEl.style.width = `${canvas.width}px`;
    canvasEl.style.height = `${canvas.height}px`;
    canvasEl.style.transform = `scale(${zoom})`;
    canvasEl.style.backgroundColor = styleColor(template.style.background, template.style.opacity);
    canvasEl.style.color = template.style.text;
    canvasEl.style.borderRadius = `${template.style.radius}px`;
    canvasEl.style.setProperty("--menu-panel", template.style.panel);
    canvasEl.style.setProperty("--menu-text", template.style.text);
    canvasEl.style.setProperty("--menu-accent", template.style.accent);
    canvasEl.style.setProperty("--menu-radius", `${template.style.radius}px`);
    stageEl.style.width = `${canvas.width * zoom}px`;
    stageEl.style.height = `${canvas.height * zoom}px`;
    canvasEl.classList.toggle("preview", preview);
    canvasEl.classList.toggle("no-grid", !snap || preview);
    canvasEl.classList.toggle("snapping", snap);

    const children: (HTMLElement | null)[] = template.widgets.map((widget) => renderWidget(widget));
    if (!template.widgets.length) {
      children.push(h("div.mb-empty-hint", "Drag a brick from the left or click one to start."));
    }
    clear(canvasEl, ...children);
  }

  function renderWidget(widget: MenuWidget): HTMLElement {
    const tmpl = template!;
    const selected = !preview && selectedWidgetId === widget.id;
    const z = widget.z ?? defaultZ(widget.kind);
    const style = `left:${widget.x}px;top:${widget.y}px;width:${widget.w}px;height:${widget.h}px;z-index:${z};`;
    const accent = tmpl.style.accent;
    const text = tmpl.style.text;
    const panel = widget.color || tmpl.style.panel;
    let inner: HTMLElement | null = null;
    switch (widget.kind) {
      case "panel":
        inner = h("div.mb-widget-inner.mb-preview-panel", { style: `background:${panel};border-color:${styleColor(accent, 0.22)};border-radius:${tmpl.style.radius}px` });
        break;
      case "group":
        inner = h("div.mb-widget-inner.mb-preview-group", { style: `background:${panel};border-color:${styleColor(accent, 0.22)};border-radius:${tmpl.style.radius}px` },
          widget.label ? h("span.mb-preview-group-title", { style: `color:${accent}` }, widget.label) : null);
        break;
      case "label":
        inner = h("div.mb-widget-inner.mb-preview-label", { style: `color:${widget.color || text};justify-content:${widget.align === "center" ? "center" : widget.align === "right" ? "flex-end" : "flex-start"};text-align:${widget.align || "left"}` },
          h("span", widget.label || "Label"));
        break;
      case "checkbox": {
        const on = widget.default === true;
        inner = h("div.mb-widget-inner.mb-preview-checkbox",
          h("span.mb-check-box", { style: on ? `background:${accent};border-color:${accent}` : `border-color:${styleColor(text, 0.45)}` }, on ? "\u2713" : ""),
          h("span.mb-preview-text", { style: `color:${widget.color || text}` }, widget.label || "Checkbox"));
        break;
      }
      case "slider": {
        const min = widget.min ?? 0;
        const max = widget.max ?? 100;
        const value = typeof widget.default === "number" ? widget.default : min;
        const pct = max > min ? clamp(((value - min) / (max - min)) * 100, 0, 100) : 0;
        inner = h("div.mb-widget-inner.mb-preview-slider",
          h("div.mb-preview-row", h("span.mb-preview-text", { style: `color:${widget.color || text}` }, widget.label || "Slider"),
            h("span.mb-preview-value", { style: `color:${styleColor(text, 0.6)}` }, String(value))),
          h("div.mb-slider-track", { style: `background:${styleColor(text, 0.16)}` },
            h("div.mb-slider-fill", { style: `width:${pct}%;background:${accent}` }),
            h("div.mb-slider-knob", { style: `left:${pct}%;background:${text}` })));
        break;
      }
      case "keybind":
        inner = h("div.mb-widget-inner.mb-preview-keybind",
          h("span.mb-preview-text", { style: `color:${widget.color || text}` }, widget.label || "Keybind"),
          h("span.mb-keycap", { style: `color:${text};border-color:${styleColor(text, 0.3)};background:${styleColor(text, 0.07)}` }, widget.key || "F1"));
        break;
      case "combo": {
        const options = widget.options || [];
        const value = typeof widget.default === "string" ? widget.default : options[0] || "Choose";
        inner = h("div.mb-widget-inner.mb-preview-combo",
          h("span.mb-preview-text", { style: `color:${widget.color || text}` }, widget.label || "Combo"),
          h("span.mb-combo-box", { style: `color:${text};border-color:${styleColor(text, 0.25)};background:${styleColor(panel, 0.85)}` },
            h("span", value), h("span.mb-combo-arrow", { style: `color:${accent}` }, "\u25be")));
        break;
      }
      case "button":
        inner = h("div.mb-widget-inner.mb-preview-button", { style: `color:${text};border-color:${styleColor(accent, 0.45)};background:${styleColor(accent, 0.2)}` }, widget.label || "Button");
        break;
      case "separator":
        inner = h("div.mb-widget-inner.mb-preview-separator", h("span", { style: `background:${styleColor(text, 0.25)}` }));
        break;
    }
    const el = h(`div.mb-widget.kind-${widget.kind}${selected ? ".selected" : ""}${preview ? ".in-preview" : ""}`, {
      style,
      title: preview ? undefined : `${kindTitle(widget.kind)} \u00b7 ${widget.id}`,
      "data-id": widget.id,
      onpointerdown: (e: PointerEvent) => beginDrag(e, widget, null),
    },
      inner,
      selected ? HANDLES.map((handle) => h(`div.mb-handle.h-${handle}`, {
        "data-handle": handle,
        onpointerdown: (e: PointerEvent) => beginDrag(e, widget, handle),
      })) : null);
    return el;
  }

  // ----- side panels -----

  function renderTemplateList() {
    const listed = listedTemplates();
    clear(templateListEl,
      listed.length ? listed.map((item) => {
        const active = !!template && item.id === template.id;
        const unsaved = active && !templates.some((t) => t.id === item.id);
        return h(`button.mb-template${active ? ".on" : ""}`, {
          type: "button",
          onclick: () => selectTemplate(item.id),
          title: item.id,
        },
          h("span.mb-template-name", item.name || "Untitled menu"),
          h("span.mb-template-meta", h("span", `${item.widgets.length} brick${item.widgets.length === 1 ? "" : "s"}`),
            unsaved ? h("span.mb-unsaved", "not saved") : active && dirty ? h("span.mb-unsaved", "unsaved") : null));
      }) : h("div.hint.mb-side-empty", "No saved templates yet."));
  }

  function renderPalette() {
    clear(paletteEl, BRICKS.map((def) =>
      h(`button.mb-brick${preview ? ".is-disabled" : ""}`, {
        type: "button",
        disabled: !template || loading || !!loadError || preview,
        title: `${def.hint} (${def.w} \u00d7 ${def.h})`,
        onpointerdown: (e: PointerEvent) => startPaletteDrag(e, def),
        onclick: () => addWidgetByClick(def),
      },
        h("span.mb-brick-glyph", def.glyph),
        h("span.mb-brick-text", h("span.mb-brick-name", def.label), h("span.mb-brick-hint", def.hint)))));
  }

  function renderToolbar() {
    const nameInput = h("input.mb-name", {
      type: "text",
      value: template?.name || "",
      placeholder: "Menu name",
      "aria-label": "Menu name",
      disabled: !template || preview,
    }) as HTMLInputElement;
    let nameBase = template ? clone(template) : null;
    nameInput.addEventListener("input", () => {
      if (!template) return;
      const isNew = !templates.some((t) => t.id === template!.id);
      template.name = nameInput.value;
      // A template that has never been saved takes its id from the name; a saved one
      // keeps its id so existing runs and snapshots still point at it.
      if (isNew) template.id = uniqueTemplateId(template.name);
      dirty = true;
      statusText = "";
      statusIsError = false;
      updateStatus();
      renderTemplateList();
    });
    nameInput.addEventListener("change", () => {
      if (template && nameBase && JSON.stringify(nameBase) !== JSON.stringify(template)) {
        pushUndo(nameBase);
        nameBase = clone(template);
        renderToolbar();
      }
    });

    statusEl = h("span.mb-status");
    statusEl.title = statusText;
    updateStatus();

    const button = (text: string, action: () => void, disabled = false, cls = "btn-line", title = "") =>
      h(`button.btn.${cls}.btn-small`, { type: "button", disabled: disabled || !template, title: title || text, onclick: action }, text);

    const zoomOut = () => {
      zoom = clamp(Math.round((zoom - 0.1) * 10) / 10, 0.5, 1.5);
      renderCanvas();
      renderToolbar();
    };
    const zoomIn = () => {
      zoom = clamp(Math.round((zoom + 0.1) * 10) / 10, 0.5, 1.5);
      renderCanvas();
      renderToolbar();
    };

    clear(toolbarEl,
      h("div.mb-toolbar-row",
        nameInput,
        statusEl),
      h("div.mb-toolbar-row.mb-tools",
        h("div.mb-tool-group",
          button("Undo", undo, !undoStack.length, "btn-quiet", "Undo (Ctrl+Z)"),
          button("Redo", redo, !redoStack.length, "btn-quiet", "Redo (Ctrl+Y)")),
        h("div.mb-tool-group",
          button(snap ? "Snap 8 px: on" : "Snap: off", () => { snap = !snap; renderCanvas(); renderToolbar(); }, false, snap ? "btn-line" : "btn-quiet", "Toggle grid snapping")),
        h("div.mb-tool-group",
          h("button.btn.btn-quiet.btn-small", { type: "button", disabled: !template, title: "Zoom out", onclick: zoomOut }, "\u2212"),
          h("button.btn.btn-quiet.btn-small.mb-zoom", { type: "button", disabled: !template, title: "Reset zoom to 100%", onclick: () => { zoom = 1; renderCanvas(); renderToolbar(); } }, `${Math.round(zoom * 100)}%`),
          h("button.btn.btn-quiet.btn-small", { type: "button", disabled: !template, title: "Zoom in", onclick: zoomIn }, "+")),
        h("div.mb-tool-group.mb-tool-grow",
          button(preview ? "Exit preview" : "Preview", () => { preview = !preview; if (preview) selectedWidgetId = null; renderAll(); }, false, preview ? "btn-line" : "btn-quiet", "Preview without builder chrome")),
        h("div.mb-tool-group",
          button("Duplicate", () => void duplicateTemplate(), false, "btn-line", "Duplicate this template"),
          button("Delete", () => void deleteTemplate(), false, "btn-line", "Delete this template"),
          button("Save", () => void persist(), false, "btn-dark", "Save (Ctrl+S)"))));
  }

  function renderWorkspace() {
    if (loading) {
      clear(workspaceEl, h("div.empty", h("div.big", "Opening the menu builder"), "Reading your saved templates\u2026"));
      stageEl = null;
      canvasEl = null;
      return;
    }
    if (loadError) {
      clear(workspaceEl,
        h("div.notice.err", `Could not load menu templates: ${loadError}`),
        h("div", { style: "margin-top:calc(14px * var(--space))" },
          h("button.btn.btn-dark", { type: "button", onclick: () => void loadTemplates() }, "Try again")));
      stageEl = null;
      canvasEl = null;
      return;
    }
    if (!template) {
      clear(workspaceEl, h("div.empty", h("div.big", "No menu template"), "Pick New to start one."));
      stageEl = null;
      canvasEl = null;
      return;
    }
    canvasEl = h("div.mb-canvas", {
      tabindex: "0",
      "aria-label": `${template.name} canvas`,
      onpointerdown: (e: PointerEvent) => {
        if (e.target === canvasEl) selectWidget(null);
      },
    });
    stageEl = h("div.mb-stage", canvasEl);
    clear(workspaceEl,
      h("div.mb-viewport", stageEl),
      h("div.mb-canvas-foot",
        h("span.hint", preview ? "Previewing the menu as it will be drawn." : "Drag a brick onto the canvas. Drag the body to move, the handles to resize. Shift keeps proportions."),
        h("span.hint.mono", `${template.canvas.width} \u00d7 ${template.canvas.height} logical px`)));
    renderCanvas();
  }

  // ----- inspector -----

  function liveUndo(el: HTMLElement, onChange?: () => void) {
    let base = template ? clone(template) : null;
    el.addEventListener("change", () => {
      if (template && base && JSON.stringify(base) !== JSON.stringify(template)) {
        pushUndo(base);
        base = clone(template);
        renderToolbar();
        onChange?.();
      }
    });
  }

  function numberField(label: string, value: number, commit: (value: number) => void, step = 1, min?: number, max?: number): HTMLElement {
    return h("label.mb-prop", h("span.mb-prop-name", label),
      h("input.mono", {
        type: "number", value: String(value), step: String(step),
        min: min === undefined ? undefined : String(min),
        max: max === undefined ? undefined : String(max),
        onchange: (e: Event) => {
          const n = Number((e.target as HTMLInputElement).value);
          if (Number.isFinite(n)) commit(n);
        },
      }));
  }

  function textField(label: string, value: string, onInput: (value: string) => void, placeholder = ""): HTMLElement {
    const input = h("input", {
      type: "text", value, placeholder,
      oninput: (e: Event) => onInput((e.target as HTMLInputElement).value),
    }) as HTMLInputElement;
    liveUndo(input);
    return h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", label), input);
  }

  function styleColorField(label: string, key: "background" | "panel" | "text" | "accent"): HTMLElement {
    if (!template) return h("div");
    const current = template.style[key];
    const swatch = h("input.mb-swatch", { type: "color", value: color6(current), "aria-label": `${label} colour` }) as HTMLInputElement;
    const text = h("input.mono", { type: "text", value: current, spellcheck: "false", "aria-label": label }) as HTMLInputElement;
    swatch.addEventListener("input", () => {
      if (!template) return;
      template.style[key] = swatch.value;
      text.value = swatch.value;
      markDirty();
      renderCanvas();
    });
    liveUndo(swatch, renderToolbar);
    text.addEventListener("input", () => {
      if (!template || !isHexColor(text.value)) return;
      template.style[key] = text.value.trim();
      swatch.value = color6(text.value);
      markDirty();
      renderCanvas();
    });
    liveUndo(text, renderToolbar);
    return h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", label), h("div.mb-color-row", swatch, text));
  }

  function styleRangeField(label: string, key: "radius" | "opacity", min: number, max: number, step: number): HTMLElement {
    if (!template) return h("div");
    const valueEl = h("span.mb-range-value.mono", String(template.style[key]));
    const input = h("input", {
      type: "range", min: String(min), max: String(max), step: String(step), value: String(template.style[key]),
      oninput: (e: Event) => {
        if (!template) return;
        const value = Number((e.target as HTMLInputElement).value);
        template.style[key] = value;
        valueEl.textContent = String(value);
        markDirty();
        renderCanvas();
      },
    }) as HTMLInputElement;
    liveUndo(input, renderToolbar);
    return h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", label), h("div.mb-range-row", input, valueEl));
  }

  function alignField(widget: MenuWidget): HTMLElement {
    const select = h("select", {
      onchange: (e: Event) => {
        if (!template) return;
        const before = clone(template);
        widget.align = (e.target as HTMLSelectElement).value as MenuAlign;
        pushUndo(before);
        markDirty();
        renderCanvas();
        renderToolbar();
      },
    }, h("option", { value: "left" }, "Left"), h("option", { value: "center" }, "Center"), h("option", { value: "right" }, "Right")) as HTMLSelectElement;
    select.value = widget.align || "left";
    return h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Align"), select);
  }

  function renderWidgetInspector(widget: MenuWidget) {
    if (!template) return;
    const commitRect = (patch: Partial<Rect>) => {
      if (!template) return;
      const before = clone(template);
      const next = clampRect({ x: widget.x, y: widget.y, w: widget.w, h: widget.h, ...patch }, template.canvas);
      widget.x = next.x; widget.y = next.y; widget.w = next.w; widget.h = next.h;
      pushUndo(before);
      renderCanvas();
      renderInspector();
      renderToolbar();
    };
    const commitValue = (apply: () => void) => {
      if (!template) return;
      const before = clone(template);
      apply();
      pushUndo(before);
      renderCanvas();
      renderInspector();
      renderToolbar();
    };

    const parts: (HTMLElement | null)[] = [
      h("div.mb-inspector-title", h("span.mb-inspector-kind", kindTitle(widget.kind)), h("span.mono.mute", widget.id)),
      textField("Label", widget.label, (value) => {
        if (!template) return;
        widget.label = value;
        markDirty();
        renderCanvas();
      }, "Text shown on the brick"),
      h("div.mb-prop-grid",
        numberField("X", Math.round(widget.x), (v) => commitRect({ x: v })),
        numberField("Y", Math.round(widget.y), (v) => commitRect({ y: v })),
        numberField("W", Math.round(widget.w), (v) => commitRect({ w: v }), 1, 8),
        numberField("H", Math.round(widget.h), (v) => commitRect({ h: v }), 1, 8)),
    ];

    if (widget.kind === "label" || widget.kind === "button") parts.push(alignField(widget));
    if (widget.kind === "checkbox") {
      const box = h("input", { type: "checkbox", checked: widget.default === true, onchange: (e: Event) => {
        commitValue(() => { widget.default = (e.target as HTMLInputElement).checked; });
      } }) as HTMLInputElement;
      parts.push(h("label.switch.mb-switch", box, h("span", "Checked by default")));
    }
    if (widget.kind === "slider") {
      parts.push(h("div.mb-prop-grid",
        numberField("Min", widget.min ?? 0, (v) => commitValue(() => { widget.min = v; }), 1),
        numberField("Max", widget.max ?? 100, (v) => commitValue(() => { widget.max = v; }), 1),
        numberField("Step", widget.step ?? 1, (v) => commitValue(() => { widget.step = v; }), 0.1),
        numberField("Default", typeof widget.default === "number" ? widget.default : (widget.min ?? 0), (v) => commitValue(() => { widget.default = v; }), 0.1)));
    }
    if (widget.kind === "keybind") {
      const input = h("input.mono", { type: "text", value: widget.key || "", placeholder: "F1", spellcheck: "false", oninput: (e: Event) => {
        widget.key = (e.target as HTMLInputElement).value;
        markDirty();
      } }) as HTMLInputElement;
      liveUndo(input, renderToolbar);
      parts.push(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Default key"), input));
    }
    if (widget.kind === "combo") {
      const options = widget.options || [];
      const optionsArea = h("textarea.mono.mb-options", {
        spellcheck: "false",
        value: options.join("\n"),
        rows: "4",
        placeholder: "One option per line",
      }) as HTMLTextAreaElement;
      optionsArea.addEventListener("change", () => {
        if (!template) return;
        const before = clone(template);
        const next = optionsArea.value.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
        if (!next.length) next.push("Option 1");
        widget.options = next;
        if (typeof widget.default !== "string" || !next.includes(widget.default)) widget.default = next[0];
        optionsArea.value = next.join("\n");
        pushUndo(before);
        renderCanvas();
        renderInspector();
        renderToolbar();
      });
      const defaultSelect = h("select", {
        onchange: (e: Event) => {
          commitValue(() => { widget.default = (e.target as HTMLSelectElement).value; });
        },
      }, options.map((option) => h("option", { value: option }, option))) as HTMLSelectElement;
      defaultSelect.value = typeof widget.default === "string" && options.includes(widget.default) ? widget.default : options[0] || "";
      parts.push(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Options (one per line)"), optionsArea));
      parts.push(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Default option"), defaultSelect));
    }
    if (widget.kind === "panel" || widget.kind === "group") {
      const input = h("input.mono", {
        type: "text", value: widget.color || template.style.panel, placeholder: template.style.panel, spellcheck: "false",
        oninput: (e: Event) => {
          const value = (e.target as HTMLInputElement).value.trim();
          if (!isHexColor(value)) return;
          widget.color = value;
          markDirty();
          renderCanvas();
        },
      }) as HTMLInputElement;
      liveUndo(input, renderToolbar);
      parts.push(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Fill colour"), input));
    }
    parts.push(h("div.mb-prop-grid",
      numberField("Z order", widget.z ?? defaultZ(widget.kind), (v) => commitValue(() => { widget.z = clamp(Math.round(v), -100, 100); }), 1, -100, 100),
      h("div.mb-prop-actions",
        h("button.btn.btn-quiet.btn-small", { type: "button", title: "Send backward", onclick: () => changeZ(-1) }, "\u2193"),
        h("button.btn.btn-quiet.btn-small", { type: "button", title: "Bring forward", onclick: () => changeZ(1) }, "\u2191"))));
    parts.push(h("div.mb-inspector-actions",
      h("button.btn.btn-line.btn-small", { type: "button", onclick: duplicateSelectedWidget, title: "Duplicate (Ctrl+D)" }, "Duplicate"),
      h("button.btn.btn-line.btn-small", { type: "button", onclick: removeSelectedWidget, title: "Delete (Del)" }, "Remove")));
    clear(inspectorEl, ...parts);
  }

  function renderTemplateInspector() {
    if (!template) {
      clear(inspectorEl, h("div.hint", "Select a saved template to inspect its canvas and style."));
      return;
    }
    const commitCanvas = (key: "width" | "height", raw: number) => {
      if (!template) return;
      const before = clone(template);
      const value = clamp(Math.round(raw), 160, 2000);
      if (template.canvas[key] === value) { renderInspector(); return; }
      template.canvas[key] = value;
      template.widgets = template.widgets.map((w) => ({ ...w, ...clampRect(w, template!.canvas) }));
      pushUndo(before);
      renderAll();
    };
    const widthField = numberField("Width", template.canvas.width, (v) => commitCanvas("width", v), 1, 160, 2000);
    const heightField = numberField("Height", template.canvas.height, (v) => commitCanvas("height", v), 1, 160, 2000);
    clear(inspectorEl,
      h("div.mb-inspector-title", h("span.mb-inspector-kind", "Template"), h("span.mono.mute", template.id)),
      h("div.mb-prop-grid", widthField, heightField),
      h("div.mb-inspector-subhead", "Style"),
      styleColorField("Background", "background"),
      styleColorField("Panel", "panel"),
      styleColorField("Text", "text"),
      styleColorField("Accent", "accent"),
      styleRangeField("Corner radius", "radius", 0, 32, 1),
      styleRangeField("Opacity", "opacity", 0.2, 1, 0.01),
      h("div.mb-inspector-actions",
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => void duplicateTemplate() }, "Duplicate template"),
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => void deleteTemplate(), disabled: template.id === "default" }, "Delete template")),
      h("p.hint.mb-inspector-note", "Select a brick on the canvas to edit its label, values, position, and size."));
  }

  function renderInspector() {
    inspectorHintEl.textContent = preview ? "Preview" : selectedWidgetId ? "Brick" : "Template";
    if (!template || loading || loadError) {
      clear(inspectorEl, h("div.hint", loading ? "Loading\u2026" : "No template selected."));
      return;
    }
    if (preview) {
      const count = template.widgets.length;
      clear(inspectorEl,
        h("div.mb-inspector-title", h("span.mb-inspector-kind", "Preview"), h("span.mono.mute", `${count} bricks`)),
        h("p.hint", "The canvas shows the menu without builder chrome. Exit preview in the toolbar to edit."),
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => { preview = false; renderAll(); } }, "Exit preview"));
      return;
    }
    const widget = widgetById(selectedWidgetId);
    if (widget) renderWidgetInspector(widget);
    else renderTemplateInspector();
  }

  function renderAll() {
    renderTemplateList();
    renderPalette();
    renderToolbar();
    renderWorkspace();
    renderInspector();
  }

  // ----- keyboard -----
  function onKey(e: KeyboardEvent) {
    const target = e.target as HTMLElement | null;
    const typing = !!target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT" || target.isContentEditable);
    if (e.key === "Escape" && cancelDrag) {
      e.preventDefault();
      cancelDrag();
      return;
    }
    const mod = e.ctrlKey || e.metaKey;
    // After the AI helper replies, its empty input keeps focus. Let the menu shortcuts
    // still reach Undo/Redo/Save there while a draft is empty.
    const aiShortcut = mod
      && ["s", "z", "y"].includes(e.key.toLowerCase())
      && target instanceof HTMLTextAreaElement
      && target.classList.contains("mb-ai-input")
      && target.value === "";
    if ((typing && !aiShortcut) || !template) return;
    if (mod && e.key.toLowerCase() === "s") {
      e.preventDefault();
      void persist();
    } else if (mod && e.key.toLowerCase() === "z") {
      e.preventDefault();
      if (e.shiftKey) redo(); else undo();
    } else if (mod && e.key.toLowerCase() === "y") {
      e.preventDefault();
      redo();
    } else if (mod && e.key.toLowerCase() === "d") {
      e.preventDefault();
      duplicateSelectedWidget();
    } else if ((e.key === "Delete" || e.key === "Backspace") && selectedWidgetId) {
      e.preventDefault();
      removeSelectedWidget();
    } else if (selectedWidgetId && ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(e.key)) {
      e.preventDefault();
      const step = e.shiftKey ? 8 : 1;
      if (e.key === "ArrowLeft") nudgeSelected(-step, 0);
      else if (e.key === "ArrowRight") nudgeSelected(step, 0);
      else if (e.key === "ArrowUp") nudgeSelected(0, -step);
      else nudgeSelected(0, step);
    }
  }

  document.addEventListener("keydown", onKey);
  app.onLeave(() => {
    document.removeEventListener("keydown", onKey);
    cancelDrag?.();
  });

  renderAll();
  void loadTemplates();
  return page;
}
