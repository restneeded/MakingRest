import { api, BrokenMenuTemplate, MenuAlign, MenuTemplate, MenuWidget, MenuWidgetKind } from "../api";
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
import {
  addWidget as addTo,
  blankTemplate,
  clone,
  defaultZ,
  type Diagnostic,
  duplicateWidget,
  errorsIn,
  isHexColor,
  marker,
  MenuDocument,
  problemsAt,
  resizeCanvas,
  setOptions,
  setSliderValue,
  type SliderField,
  sliderValue,
  uniqueTemplateId,
  uniqueTemplateName,
  validateTemplate,
} from "../menu-model";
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
function styleColor(hex: string, alpha = 1): string {
  const m = /^#?([0-9a-fA-F]{6})([0-9a-fA-F]{2})?$/.exec(hex);
  if (!m) return "inherit";
  const value = m[1];
  const a = m[2] ? parseInt(m[2], 16) / 255 : 1;
  return `rgba(${parseInt(value.slice(0, 2), 16)}, ${parseInt(value.slice(2, 4), 16)}, ${parseInt(value.slice(4, 6), 16)}, ${(a * alpha).toFixed(3)})`;
}

function color6(hex: string): string {
  const m = /^#?([0-9a-fA-F]{6})/.exec(hex);
  return m ? `#${m[1].toLowerCase()}` : "#000000";
}

/** A colour as CSS. One that is not valid yet, while it is typed, is not drawn. */
function shownColor(hex: string): string {
  return isHexColor(hex) ? hex : "inherit";
}

const plural = (n: number, noun: string) => `${n} ${noun}${n === 1 ? "" : "s"}`;

function kindTitle(kind: MenuWidgetKind): string {
  return kind.charAt(0).toUpperCase() + kind.slice(1);
}

export function menuBuilderView(app: App): HTMLElement {
  let templates: MenuTemplate[] = [];
  let broken: BrokenMenuTemplate[] = [];
  const doc = new MenuDocument();
  let selectedWidgetId: string | null = null;
  let preview = false;
  let snap = true;
  let zoom = 1;
  let loading = true;
  let loadError: string | null = null;
  let statusText = "";
  let statusIsError = false;
  let cancelDrag: (() => void) | null = null;
  let suppressPaletteClick = false;
  let activePanel: "inspector" | "ai" = "inspector";
  let problems: Diagnostic[] = [];
  /** The inspector's fields that can show a problem. */
  let fields: { el: HTMLElement; note: HTMLElement; widget: string | null; field: string }[] = [];

  const templateListEl = h("div.mb-template-list");
  const brokenEl = h("div.mb-broken");
  const paletteEl = h("div.mb-palette");
  const toolbarEl = h("div.mb-toolbar");
  const workspaceEl = h("div.mb-workspace");
  const inspectorHintEl = h("span.hint.mb-inspector-hint", "Select a brick");
  const inspectorEl = h("div.mb-inspector-body");
  const problemsEl = h("div.mb-problems");
  const inspectorPaneEl = h("div.mb-panel-pane.mb-inspector-pane",
    h("div.mb-inspector-meta", inspectorHintEl),
    inspectorEl,
    problemsEl);
  let canvasEl: HTMLElement | null = null;
  let stageEl: HTMLElement | null = null;
  let statusEl: HTMLElement | null = null;
  let nameEl: HTMLInputElement | null = null;

  const isSaved = (id: string) => templates.some((t) => t.id === id);
  // A broken file keeps its id, so a new menu is never saved over it.
  const takenIds = () => [...templates, ...broken].map((t) => t.id);

  function applyAiTemplate(generated: MenuTemplate): boolean {
    if (!doc.template) return false;
    cancelDrag?.();
    const name = generated.name.trim() || "AI menu";
    doc.applyGenerated(generated, isSaved(doc.template.id) ? undefined : { name, id: uniqueTemplateId(name, takenIds()) });
    selectedWidgetId = null;
    preview = false;
    clearStatus();
    renderAll();
    return true;
  }

  const aiPane = menuAiPane({
    app,
    currentTemplate: () => doc.template,
    tag: () => doc.tag(),
    isCurrent: (tag) => doc.isCurrent(tag),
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
      brokenEl,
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
    if (!doc.template) return templates;
    if (isSaved(doc.template.id)) {
      return templates.map((t) => (t.id === doc.template!.id ? doc.template! : t));
    }
    return [doc.template, ...templates];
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

  function clearStatus() {
    statusText = "";
    statusIsError = false;
  }

  function updateStatus() {
    if (!statusEl) return;
    const errors = errorsIn(problems);
    if (statusText) {
      statusEl.textContent = statusText;
      statusEl.className = statusIsError ? "mb-status err" : "mb-status";
      statusEl.title = statusText;
    } else if (errors.length) {
      statusEl.textContent = `${plural(errors.length, "problem")} to fix`;
      statusEl.className = "mb-status err";
      statusEl.title = errors.map((d) => d.message).join("\n");
    } else {
      statusEl.textContent = doc.dirty ? "Unsaved changes" : "All changes saved";
      statusEl.className = doc.dirty ? "mb-status dirty" : "mb-status";
      statusEl.title = "";
    }
  }

  /** Counts an edit made in place and shows what it broke or fixed. */
  function markDirty() {
    doc.touch();
    clearStatus();
    paintProblems();
  }

  function pushUndo(before: MenuTemplate) {
    doc.commit(before);
    clearStatus();
  }

  // ----- problems -----

  function mark(el: HTMLElement, found: Diagnostic[]) {
    const severity = marker(found)?.severity;
    el.classList.toggle("has-error", severity === "error");
    el.classList.toggle("has-warning", severity === "warning");
  }

  /** Lets a field show the problems validation finds with it. */
  function marked(el: HTMLElement, widget: string | null, field: string): HTMLElement {
    const note = h("span.mb-field-note");
    el.append(note);
    fields.push({ el, note, widget, field });
    return el;
  }

  /** Checks the template as it now is and marks the bricks and fields with problems. It
   *  rebuilds no field, so it is safe while one is being typed in. */
  function paintProblems() {
    problems = doc.template && !loading && !loadError ? validateTemplate(doc.template) : [];
    const shown = preview ? [] : problems;
    for (const el of canvasEl ? [...canvasEl.children] as HTMLElement[] : []) {
      if (el.dataset.id === undefined) continue;
      const found = problemsAt(shown, el.dataset.id);
      mark(el, found);
      el.title = preview ? "" : [el.dataset.name, marker(found)?.text].filter(Boolean).join("\n");
    }
    for (const { el, note, widget, field } of fields) {
      const found = problemsAt(shown, widget, field);
      mark(el, found);
      note.textContent = marker(found)?.text ?? "";
      note.hidden = !found.length;
    }
    if (nameEl) {
      const found = problemsAt(shown, null, "name");
      mark(nameEl, found);
      nameEl.title = marker(found)?.text ?? "";
    }
    problemsEl.hidden = !shown.length;
    clear(problemsEl,
      h("div.mb-inspector-subhead", "Problems"),
      shown.map((d) => h(`button.mb-problem.${d.severity}`, { type: "button", onclick: () => showProblem(d) }, d.message)));
    updateStatus();
  }

  /** Opens the field a problem is about. */
  function showProblem(d: Diagnostic) {
    if (preview) { preview = false; renderAll(); }
    if (activePanel !== "inspector") showPanel("inspector");
    if (selectedWidgetId !== d.widget) selectWidget(d.widget);
    const el = d.widget === null && d.field === "name"
      ? nameEl
      : fields.find((f) => f.widget === d.widget && f.field === d.field)?.el.querySelector<HTMLElement>("input, textarea, select");
    el?.focus();
  }

  // ----- templates -----

  function openTemplate(next: MenuTemplate | null, isDirty = false) {
    cancelDrag?.();
    doc.open(next, isDirty);
    selectedWidgetId = null;
    preview = false;
    clearStatus();
  }

  /** Opens the wanted template, else the default, else any, else a blank one. */
  function openFallback(wanted?: string) {
    const picked = templates.find((t) => t.id === wanted) || templates.find((t) => t.id === "default") || templates[0];
    openTemplate(picked || blankTemplate(uniqueTemplateId("menu", takenIds()), "Untitled menu"));
  }

  async function readTemplates() {
    ({ templates, broken } = await api.menuTemplates());
  }

  async function loadTemplates(preferId?: string) {
    loading = true;
    loadError = null;
    renderAll();
    try {
      await readTemplates();
      openFallback(preferId || doc.template?.id);
      zoom = 1;
    } catch (e) {
      loadError = errorText(e);
      templates = [];
      broken = [];
      openTemplate(null);
    }
    loading = false;
    renderAll();
    if (activePanel === "ai") aiPane.refresh();
  }

  function selectTemplate(id: string) {
    if (!doc.template || doc.template.id === id) return;
    if (doc.dirty && !confirm("Discard unsaved changes to this menu?")) return;
    const next = templates.find((t) => t.id === id);
    if (!next) return;
    openTemplate(next);
    renderAll();
  }

  function newTemplate() {
    if (doc.dirty && !confirm("Discard unsaved changes to this menu?")) return;
    const name = uniqueTemplateName("Untitled menu", templates.map((t) => t.name));
    openTemplate(blankTemplate(uniqueTemplateId(name, takenIds()), name), true);
    zoom = 1;
    renderAll();
  }

  async function persist(showToast = true): Promise<boolean> {
    if (!doc.template) return false;
    const errors = errorsIn(validateTemplate(doc.template));
    if (errors.length) {
      showProblem(errors[0]);
      setError(`Not saved: ${plural(errors.length, "problem")} to fix`);
      toast(`Not saved. ${errors[0].message}`, true);
      return false;
    }
    const tag = doc.tag()!;
    try {
      const saved = await api.menuTemplateSave(clone(doc.template));
      templates = isSaved(saved.id)
        ? templates.map((t) => (t.id === saved.id ? clone(saved) : t))
        : [...templates, clone(saved)];
      if (showToast) toast(`Saved ${saved.name}`);
      // Edits made during the save stay on the canvas, still unsaved.
      if (!doc.saved(saved, tag)) {
        renderTemplateList();
        return false;
      }
      statusText = "Saved";
      statusIsError = false;
      renderAll();
      return true;
    } catch (e) {
      if (doc.isCurrent(tag)) setError(errorText(e));
      toast(errorText(e), true);
      return false;
    }
  }

  async function duplicateTemplate() {
    if (doc.dirty && !(await persist(false))) return;
    if (!doc.template) return;
    const { id, name } = doc.template;
    const tag = doc.tag();
    try {
      const copy = await api.menuTemplateDuplicate(id, `${name} copy`);
      await readTemplates();
      if (doc.isCurrent(tag)) {
        openTemplate(copy);
        statusText = "Duplicated";
        renderAll();
      } else {
        renderTemplateList();
      }
      toast(`Created ${copy.name}`);
    } catch (e) {
      if (doc.isCurrent(tag)) setError(errorText(e));
      toast(errorText(e), true);
    }
  }

  async function deleteTemplate() {
    if (!doc.template) return;
    const { id, name } = doc.template;
    if (id === "default") {
      toast("The built-in default cannot be deleted. Duplicate it first.", true);
      return;
    }
    if (!confirm(`Delete menu template "${name}"? This cannot be undone.`)) return;
    if (!isSaved(id)) {
      openFallback();
      renderAll();
      return;
    }
    try {
      await api.menuTemplateDelete(id);
      templates = templates.filter((t) => t.id !== id);
      // Another template may have been opened meanwhile. It stays open.
      if (doc.template?.id === id) {
        openFallback();
        renderAll();
      } else {
        renderTemplateList();
      }
      toast("Menu template deleted");
    } catch (e) {
      if (doc.template?.id === id) setError(errorText(e));
      toast(errorText(e), true);
    }
  }

  function step(moved: boolean) {
    if (!moved) return;
    if (!widgetById(selectedWidgetId)) selectedWidgetId = null;
    clearStatus();
    preview = false;
    renderAll();
  }
  const undo = () => step(doc.undo());
  const redo = () => step(doc.redo());

  function widgetById(id: string | null): MenuWidget | null {
    return id ? doc.template?.widgets.find((w) => w.id === id) || null : null;
  }

  function selectWidget(id: string | null) {
    selectedWidgetId = id;
    renderCanvas();
    renderInspector();
  }

  function addWidget(def: BrickDef, x: number, y: number) {
    if (!doc.template || preview) return;
    const before = clone(doc.template);
    const rect = dropRectAt(x, y, Math.min(def.w, doc.template.canvas.width), Math.min(def.h, doc.template.canvas.height), doc.template.canvas, snap);
    selectedWidgetId = addTo(doc.template, def.kind, rect).id;
    pushUndo(before);
    preview = false;
    renderCanvas();
    renderInspector();
    renderToolbar();
    renderTemplateList();
  }

  function pointInCanvas(clientX: number, clientY: number): { x: number; y: number } | null {
    if (!canvasEl || !doc.template) return null;
    const rect = canvasEl.getBoundingClientRect();
    if (!rect.width || !rect.height) return null;
    const x = ((clientX - rect.left) * doc.template.canvas.width) / rect.width;
    const y = ((clientY - rect.top) * doc.template.canvas.height) / rect.height;
    if (x < 0 || y < 0 || x > doc.template.canvas.width || y > doc.template.canvas.height) return null;
    return { x, y };
  }

  function canvasPoint(ev: PointerEvent): { x: number; y: number } | null {
    return pointInCanvas(ev.clientX, ev.clientY);
  }

  function startPaletteDrag(ev: PointerEvent, def: BrickDef) {
    if (!doc.template || preview) return;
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
        addWidget(def, doc.template!.canvas.width / 2, doc.template!.canvas.height / 2);
      }
    };
    const onCancel = () => cleanup();
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
  }

  function addWidgetByClick(def: BrickDef) {
    if (suppressPaletteClick || !doc.template || preview) return;
    const n = doc.template.widgets.length;
    const offset = (n % 6) * 18;
    addWidget(def, doc.template.canvas.width / 2 + offset - 40, doc.template.canvas.height / 2 + offset - 60);
  }

  function beginDrag(ev: PointerEvent, widget: MenuWidget, handle: Handle | null) {
    if (!doc.template || preview || ev.button !== 0) return;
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
      x: ((ev.clientX - rect.left) * doc.template.canvas.width) / rect.width,
      y: ((ev.clientY - rect.top) * doc.template.canvas.height) / rect.height,
    };
    const before = clone(doc.template);
    const wasDirty = doc.dirty;
    const start: Rect = { x: widget.x, y: widget.y, w: widget.w, h: widget.h };
    let changed = false;
    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      cancelDrag = null;
    };
    const onMove = (e: PointerEvent) => {
      if (!doc.template) return;
      const now = canvasPoint(e);
      if (!now) return;
      const dx = now.x - startPoint.x;
      const dy = now.y - startPoint.y;
      if (Math.abs(dx) < 0.01 && Math.abs(dy) < 0.01 && !changed) return;
      const next = handle
        ? applyResize(start, handle, dx, dy, doc.template.canvas, { snap, keepAspect: e.shiftKey && handle.length === 2 })
        : applyMove(start, dx, dy, doc.template.canvas, snap);
      const target = doc.template.widgets.find((w) => w.id === widget.id);
      if (!target) return;
      target.x = next.x;
      target.y = next.y;
      target.w = next.w;
      target.h = next.h;
      changed = true;
      markDirty();
      renderCanvas();
    };
    const onUp = () => {
      cleanup();
      if (changed) pushUndo(before);
      preview = false;
      renderCanvas();
      renderInspector();
      renderToolbar();
      renderTemplateList();
    };
    const onCancel = () => {
      cleanup();
      if (doc.template && changed) doc.revert(before, wasDirty);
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
    if (!doc.template || !selectedWidgetId) return;
    const source = widgetById(selectedWidgetId);
    if (!source) return;
    const before = clone(doc.template);
    selectedWidgetId = duplicateWidget(doc.template, source).id;
    pushUndo(before);
    preview = false;
    renderCanvas();
    renderInspector();
    renderToolbar();
    renderTemplateList();
  }

  function removeSelectedWidget() {
    if (!doc.template || !selectedWidgetId) return;
    const before = clone(doc.template);
    doc.template.widgets = doc.template.widgets.filter((w) => w.id !== selectedWidgetId);
    selectedWidgetId = null;
    pushUndo(before);
    preview = false;
    renderCanvas();
    renderInspector();
    renderToolbar();
    renderTemplateList();
  }

  function changeZ(delta: number) {
    if (!doc.template) return;
    const widget = widgetById(selectedWidgetId);
    if (!widget) return;
    const before = clone(doc.template);
    widget.z = clamp((widget.z ?? defaultZ(widget.kind)) + delta, -100, 100);
    pushUndo(before);
    renderCanvas();
    renderInspector();
    renderToolbar();
  }

  function nudgeSelected(dx: number, dy: number) {
    if (!doc.template) return;
    const widget = widgetById(selectedWidgetId);
    if (!widget) return;
    const before = clone(doc.template);
    const next = applyMove(widget, dx, dy, doc.template.canvas, false);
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
    if (!canvasEl || !stageEl || !doc.template) return;
    const canvas = doc.template.canvas;
    canvasEl.style.width = `${canvas.width}px`;
    canvasEl.style.height = `${canvas.height}px`;
    canvasEl.style.transform = `scale(${zoom})`;
    canvasEl.style.backgroundColor = styleColor(doc.template.style.background, doc.template.style.opacity);
    canvasEl.style.color = doc.template.style.text;
    canvasEl.style.borderRadius = `${doc.template.style.radius}px`;
    canvasEl.style.setProperty("--menu-panel", doc.template.style.panel);
    canvasEl.style.setProperty("--menu-text", doc.template.style.text);
    canvasEl.style.setProperty("--menu-accent", doc.template.style.accent);
    canvasEl.style.setProperty("--menu-radius", `${doc.template.style.radius}px`);
    stageEl.style.width = `${canvas.width * zoom}px`;
    stageEl.style.height = `${canvas.height * zoom}px`;
    canvasEl.classList.toggle("preview", preview);
    canvasEl.classList.toggle("no-grid", !snap || preview);
    canvasEl.classList.toggle("snapping", snap);

    const children: (HTMLElement | null)[] = doc.template.widgets.map((widget) => renderWidget(widget));
    if (!doc.template.widgets.length) {
      children.push(h("div.mb-empty-hint", "Drag a brick from the left or click one to start."));
    }
    clear(canvasEl, ...children);
    paintProblems();
  }

  function renderWidget(widget: MenuWidget): HTMLElement {
    const tmpl = doc.template!;
    const selected = !preview && selectedWidgetId === widget.id;
    const z = widget.z ?? defaultZ(widget.kind);
    const style = `left:${widget.x}px;top:${widget.y}px;width:${widget.w}px;height:${widget.h}px;z-index:${z};`;
    const accent = shownColor(tmpl.style.accent);
    const text = shownColor(tmpl.style.text);
    const panel = shownColor(widget.color || tmpl.style.panel);
    const ink = shownColor(widget.color || tmpl.style.text);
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
        inner = h("div.mb-widget-inner.mb-preview-label", { style: `color:${ink};justify-content:${widget.align === "center" ? "center" : widget.align === "right" ? "flex-end" : "flex-start"};text-align:${widget.align || "left"}` },
          h("span", widget.label || "Label"));
        break;
      case "checkbox": {
        const on = widget.default === true;
        inner = h("div.mb-widget-inner.mb-preview-checkbox",
          h("span.mb-check-box", { style: on ? `background:${accent};border-color:${accent}` : `border-color:${styleColor(text, 0.45)}` }, on ? "\u2713" : ""),
          h("span.mb-preview-text", { style: `color:${ink}` }, widget.label || "Checkbox"));
        break;
      }
      case "slider": {
        const min = widget.min ?? 0;
        const max = widget.max ?? 100;
        const value = typeof widget.default === "number" ? widget.default : min;
        const pct = max > min ? clamp(((value - min) / (max - min)) * 100, 0, 100) : 0;
        inner = h("div.mb-widget-inner.mb-preview-slider",
          h("div.mb-preview-row", h("span.mb-preview-text", { style: `color:${ink}` }, widget.label || "Slider"),
            h("span.mb-preview-value", { style: `color:${styleColor(text, 0.6)}` }, String(value))),
          h("div.mb-slider-track", { style: `background:${styleColor(text, 0.16)}` },
            h("div.mb-slider-fill", { style: `width:${pct}%;background:${accent}` }),
            h("div.mb-slider-knob", { style: `left:${pct}%;background:${text}` })));
        break;
      }
      case "keybind":
        inner = h("div.mb-widget-inner.mb-preview-keybind",
          h("span.mb-preview-text", { style: `color:${ink}` }, widget.label || "Keybind"),
          h("span.mb-keycap", { style: `color:${text};border-color:${styleColor(text, 0.3)};background:${styleColor(text, 0.07)}` }, widget.key || "F1"));
        break;
      case "combo": {
        const options = widget.options || [];
        const value = typeof widget.default === "string" ? widget.default : options[0] || "Choose";
        inner = h("div.mb-widget-inner.mb-preview-combo",
          h("span.mb-preview-text", { style: `color:${ink}` }, widget.label || "Combo"),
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
      "data-id": widget.id,
      "data-name": `${kindTitle(widget.kind)} \u00b7 ${widget.id}`,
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
    const folder = broken[0]?.path.replace(/[\\/][^\\/]*$/, "");
    brokenEl.hidden = !broken.length;
    clear(brokenEl,
      h("div.err", `${plural(broken.length, "menu file")} could not be read`),
      broken.map((file) => h("div.mb-broken-file", { title: file.path }, h("span.mono", `${file.id}.json`), h("span.hint", file.error))),
      folder ? h("button.btn.btn-line.btn-small", {
        type: "button",
        onclick: () => void api.openFolder(folder).catch((e) => toast(errorText(e), true)),
      }, "Open folder") : null);
    const listed = listedTemplates();
    clear(templateListEl,
      listed.length ? listed.map((item) => {
        const active = !!doc.template && item.id === doc.template.id;
        const unsaved = active && !isSaved(item.id);
        return h(`button.mb-template${active ? ".on" : ""}`, {
          type: "button",
          onclick: () => selectTemplate(item.id),
          title: item.id,
        },
          h("span.mb-template-name", item.name || "Untitled menu"),
          h("span.mb-template-meta", h("span", `${item.widgets.length} brick${item.widgets.length === 1 ? "" : "s"}`),
            unsaved ? h("span.mb-unsaved", "not saved") : active && doc.dirty ? h("span.mb-unsaved", "unsaved") : null));
      }) : h("div.hint.mb-side-empty", "No saved templates yet."));
  }

  function renderPalette() {
    clear(paletteEl, BRICKS.map((def) =>
      h(`button.mb-brick${preview ? ".is-disabled" : ""}`, {
        type: "button",
        disabled: !doc.template || loading || !!loadError || preview,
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
      value: doc.template?.name || "",
      placeholder: "Menu name",
      "aria-label": "Menu name",
      disabled: !doc.template || preview,
    }) as HTMLInputElement;
    let nameBase = doc.template ? clone(doc.template) : null;
    nameInput.addEventListener("input", () => {
      if (!doc.template) return;
      const isNew = !isSaved(doc.template.id);
      doc.template.name = nameInput.value;
      // A template that has never been saved takes its id from the name; a saved one
      // keeps its id so existing runs and snapshots still point at it.
      if (isNew) doc.template.id = uniqueTemplateId(doc.template.name, takenIds());
      markDirty();
      renderTemplateList();
    });
    nameInput.addEventListener("change", () => {
      if (doc.template && nameBase && JSON.stringify(nameBase) !== JSON.stringify(doc.template)) {
        pushUndo(nameBase);
        nameBase = clone(doc.template);
        renderToolbar();
      }
    });

    statusEl = h("span.mb-status");
    nameEl = nameInput;
    paintProblems();

    const button = (text: string, action: () => void, disabled = false, cls = "btn-line", title = "") =>
      h(`button.btn.${cls}.btn-small`, { type: "button", disabled: disabled || !doc.template, title: title || text, onclick: action }, text);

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
          button("Undo", undo, !doc.canUndo, "btn-quiet", "Undo (Ctrl+Z)"),
          button("Redo", redo, !doc.canRedo, "btn-quiet", "Redo (Ctrl+Y)")),
        h("div.mb-tool-group",
          button(snap ? "Snap 8 px: on" : "Snap: off", () => { snap = !snap; renderCanvas(); renderToolbar(); }, false, snap ? "btn-line" : "btn-quiet", "Toggle grid snapping")),
        h("div.mb-tool-group",
          h("button.btn.btn-quiet.btn-small", { type: "button", disabled: !doc.template, title: "Zoom out", onclick: zoomOut }, "\u2212"),
          h("button.btn.btn-quiet.btn-small.mb-zoom", { type: "button", disabled: !doc.template, title: "Reset zoom to 100%", onclick: () => { zoom = 1; renderCanvas(); renderToolbar(); } }, `${Math.round(zoom * 100)}%`),
          h("button.btn.btn-quiet.btn-small", { type: "button", disabled: !doc.template, title: "Zoom in", onclick: zoomIn }, "+")),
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
    if (!doc.template) {
      clear(workspaceEl, h("div.empty", h("div.big", "No menu template"), "Pick New to start one."));
      stageEl = null;
      canvasEl = null;
      return;
    }
    canvasEl = h("div.mb-canvas", {
      tabindex: "0",
      "aria-label": `${doc.template.name} canvas`,
      onpointerdown: (e: PointerEvent) => {
        if (e.target === canvasEl) selectWidget(null);
      },
    });
    stageEl = h("div.mb-stage", canvasEl);
    clear(workspaceEl,
      h("div.mb-viewport", stageEl),
      h("div.mb-canvas-foot",
        h("span.hint", preview ? "Previewing the menu as it will be drawn." : "Drag a brick onto the canvas. Drag the body to move, the handles to resize. Shift keeps proportions."),
        h("span.hint.mono", `${doc.template.canvas.width} \u00d7 ${doc.template.canvas.height} logical px`)));
    renderCanvas();
  }

  // ----- inspector -----

  function liveUndo(el: HTMLElement, onChange?: () => void) {
    let base = doc.template ? clone(doc.template) : null;
    // Another field may have been committed since this one was drawn.
    el.addEventListener("focus", () => { base = doc.template ? clone(doc.template) : null; });
    el.addEventListener("change", () => {
      if (doc.template && base && JSON.stringify(base) !== JSON.stringify(doc.template)) {
        pushUndo(base);
        base = clone(doc.template);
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
    if (!doc.template) return h("div");
    const current = doc.template.style[key];
    const swatch = h("input.mb-swatch", { type: "color", value: color6(current), "aria-label": `${label} colour` }) as HTMLInputElement;
    const text = h("input.mono", { type: "text", value: current, spellcheck: "false", "aria-label": label }) as HTMLInputElement;
    swatch.addEventListener("input", () => {
      if (!doc.template) return;
      doc.template.style[key] = swatch.value;
      text.value = swatch.value;
      markDirty();
      renderCanvas();
    });
    liveUndo(swatch, renderToolbar);
    text.addEventListener("input", () => {
      if (!doc.template) return;
      const value = text.value.trim();
      doc.template.style[key] = value;
      if (isHexColor(value)) swatch.value = color6(value);
      markDirty();
      renderCanvas();
    });
    liveUndo(text, renderToolbar);
    return marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", label), h("div.mb-color-row", swatch, text)), null, `style.${key}`);
  }

  function styleRangeField(label: string, key: "radius" | "opacity", min: number, max: number, step: number): HTMLElement {
    if (!doc.template) return h("div");
    const valueEl = h("span.mb-range-value.mono", String(doc.template.style[key]));
    const input = h("input", {
      type: "range", min: String(min), max: String(max), step: String(step), value: String(doc.template.style[key]),
      oninput: (e: Event) => {
        if (!doc.template) return;
        const value = Number((e.target as HTMLInputElement).value);
        doc.template.style[key] = value;
        valueEl.textContent = String(value);
        markDirty();
        renderCanvas();
      },
    }) as HTMLInputElement;
    liveUndo(input, renderToolbar);
    return marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", label), h("div.mb-range-row", input, valueEl)), null, `style.${key}`);
  }

  /** A slider's number, checked on every keystroke. */
  function sliderField(label: string, widget: MenuWidget, field: SliderField, step: number): HTMLElement {
    const shown = () => String(sliderValue(widget, field));
    const input = h("input.mono", {
      type: "number", value: shown(), step: String(step),
      oninput: () => {
        setSliderValue(widget, field, input.value);
        markDirty();
        renderCanvas();
      },
    }) as HTMLInputElement;
    liveUndo(input, () => { input.value = shown(); });
    return marked(h("label.mb-prop", h("span.mb-prop-name", label), input), widget.id, field);
  }

  function alignField(widget: MenuWidget): HTMLElement {
    const select = h("select", {
      onchange: (e: Event) => {
        if (!doc.template) return;
        const before = clone(doc.template);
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
    if (!doc.template) return;
    const commitRect = (patch: Partial<Rect>) => {
      if (!doc.template) return;
      const before = clone(doc.template);
      const next = clampRect({ x: widget.x, y: widget.y, w: widget.w, h: widget.h, ...patch }, doc.template.canvas);
      widget.x = next.x; widget.y = next.y; widget.w = next.w; widget.h = next.h;
      pushUndo(before);
      renderCanvas();
      renderInspector();
      renderToolbar();
    };
    const commitValue = (apply: () => void) => {
      if (!doc.template) return;
      const before = clone(doc.template);
      apply();
      pushUndo(before);
      renderCanvas();
      renderInspector();
      renderToolbar();
    };

    const parts: (HTMLElement | null)[] = [
      h("div.mb-inspector-title", h("span.mb-inspector-kind", kindTitle(widget.kind)), h("span.mono.mute", widget.id)),
      textField("Label", widget.label, (value) => {
        if (!doc.template) return;
        widget.label = value;
        markDirty();
        renderCanvas();
      }, "Text shown on the brick"),
      h("div.mb-prop-grid",
        marked(numberField("X", Math.round(widget.x), (v) => commitRect({ x: v })), widget.id, "x"),
        marked(numberField("Y", Math.round(widget.y), (v) => commitRect({ y: v })), widget.id, "y"),
        marked(numberField("W", Math.round(widget.w), (v) => commitRect({ w: v }), 1, 8), widget.id, "w"),
        marked(numberField("H", Math.round(widget.h), (v) => commitRect({ h: v }), 1, 8), widget.id, "h")),
    ];

    if (widget.kind === "label" || widget.kind === "button") parts.push(alignField(widget));
    if (widget.kind === "checkbox") {
      const box = h("input", { type: "checkbox", checked: widget.default === true, onchange: (e: Event) => {
        commitValue(() => { widget.default = (e.target as HTMLInputElement).checked; });
      } }) as HTMLInputElement;
      parts.push(marked(h("label.switch.mb-switch", box, h("span", "Checked by default")), widget.id, "default"));
    }
    if (widget.kind === "slider") {
      parts.push(h("div.mb-prop-grid",
        sliderField("Min", widget, "min", 1),
        sliderField("Max", widget, "max", 1),
        sliderField("Step", widget, "step", 0.1),
        sliderField("Default", widget, "default", 0.1)));
    }
    if (widget.kind === "keybind") {
      const input = h("input.mono", { type: "text", value: widget.key || "", placeholder: "F1", spellcheck: "false", oninput: (e: Event) => {
        widget.key = (e.target as HTMLInputElement).value;
        markDirty();
        renderCanvas();
      } }) as HTMLInputElement;
      liveUndo(input, renderToolbar);
      parts.push(marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Default key"), input), widget.id, "key"));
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
        if (!doc.template) return;
        const before = clone(doc.template);
        setOptions(widget, optionsArea.value);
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
      parts.push(marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Options (one per line)"), optionsArea), widget.id, "options"));
      parts.push(marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Default option"), defaultSelect), widget.id, "default"));
    }
    if (widget.kind === "panel" || widget.kind === "group") {
      const input = h("input.mono", {
        type: "text", value: widget.color || doc.template.style.panel, placeholder: doc.template.style.panel, spellcheck: "false",
        oninput: (e: Event) => {
          const value = (e.target as HTMLInputElement).value.trim();
          if (value) widget.color = value;
          else delete widget.color;
          markDirty();
          renderCanvas();
        },
      }) as HTMLInputElement;
      liveUndo(input, renderToolbar);
      parts.push(marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Fill colour"), input), widget.id, "color"));
    }
    parts.push(h("div.mb-prop-grid",
      marked(numberField("Z order", widget.z ?? defaultZ(widget.kind), (v) => commitValue(() => { widget.z = clamp(Math.round(v), -100, 100); }), 1, -100, 100), widget.id, "z"),
      h("div.mb-prop-actions",
        h("button.btn.btn-quiet.btn-small", { type: "button", title: "Send backward", onclick: () => changeZ(-1) }, "\u2193"),
        h("button.btn.btn-quiet.btn-small", { type: "button", title: "Bring forward", onclick: () => changeZ(1) }, "\u2191"))));
    parts.push(h("div.mb-inspector-actions",
      h("button.btn.btn-line.btn-small", { type: "button", onclick: duplicateSelectedWidget, title: "Duplicate (Ctrl+D)" }, "Duplicate"),
      h("button.btn.btn-line.btn-small", { type: "button", onclick: removeSelectedWidget, title: "Delete (Del)" }, "Remove")));
    clear(inspectorEl, ...parts);
  }

  function renderTemplateInspector() {
    if (!doc.template) {
      clear(inspectorEl, h("div.hint", "Select a saved template to inspect its canvas and style."));
      return;
    }
    const commitCanvas = (key: "width" | "height", raw: number) => {
      if (!doc.template) return;
      const before = clone(doc.template);
      if (!resizeCanvas(doc.template, key, raw)) { renderInspector(); return; }
      pushUndo(before);
      renderAll();
    };
    const widthField = marked(numberField("Width", doc.template.canvas.width, (v) => commitCanvas("width", v), 1, 160, 2000), null, "canvas.width");
    const heightField = marked(numberField("Height", doc.template.canvas.height, (v) => commitCanvas("height", v), 1, 160, 2000), null, "canvas.height");
    clear(inspectorEl,
      h("div.mb-inspector-title", h("span.mb-inspector-kind", "Template"), h("span.mono.mute", doc.template.id)),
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
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => void deleteTemplate(), disabled: doc.template.id === "default" }, "Delete template")),
      h("p.hint.mb-inspector-note", "Select a brick on the canvas to edit its label, values, position, and size."));
  }

  function renderInspector() {
    fields = [];
    fillInspector();
    paintProblems();
  }

  function fillInspector() {
    inspectorHintEl.textContent = preview ? "Preview" : selectedWidgetId ? "Brick" : "Template";
    if (!doc.template || loading || loadError) {
      clear(inspectorEl, h("div.hint", loading ? "Loading\u2026" : "No template selected."));
      return;
    }
    if (preview) {
      const count = doc.template.widgets.length;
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
    if ((typing && !aiShortcut) || !doc.template) return;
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
    // An AI reply or a save that ends after this finds no template to change.
    doc.open(null);
  });

  renderAll();
  void loadTemplates();
  return page;
}
