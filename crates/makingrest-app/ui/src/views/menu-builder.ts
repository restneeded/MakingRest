import {
  api, BrokenMenuTemplate, MenuAction, MenuAlign, MenuCondition, MenuKeyMode, MenuPage, MenuTemplate, MenuWidget, MenuWidgetKind,
} from "../api";
import { clear, errorText, h, toast } from "../dom";
import {
  applyResize,
  clamp,
  clampRect,
  dropRectAt,
  type Handle,
  type Rect,
  rectBetween,
} from "../menu-geometry";
import { canonicalKey, captureKey } from "../menu-keys";
import {
  choiceText, comboArrow, isSlider, labelAlign, layoutWidget, type Rgba, rgba, sliderAt, sliderGrab, sliderRange, sliderText,
  statusText as liveText, swatchRect, tabRects,
} from "../menu-layout";
import { CONDITION_KINDS, isControl, isOpen, openPage, type Pages, reveal, same } from "../menu-links";
import {
  addWidget as addTo,
  type AlignEdge,
  alignWidgets,
  blankTemplate,
  bricksIn,
  canBind,
  clone,
  copyWidgets,
  defaultZ,
  type Diagnostic,
  distributeWidgets,
  duplicateWidgets,
  type EditTag,
  errorsIn,
  isHexColor,
  linkChoices,
  linkOf,
  marker,
  MenuDocument,
  moveWidgets,
  outermost,
  pasteWidgets,
  problemsAt,
  removeWidgets,
  renameWidget,
  resizeCanvas,
  resizeWidget,
  setCondition,
  setKey,
  setOptions,
  setPage,
  setSliderValue,
  type SliderField,
  sliderValue,
  uniqueTemplateId,
  uniqueTemplateName,
  validateTemplate,
  withContents,
} from "../menu-model";
import { MenuPreview, startValue } from "../menu-preview";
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
  { kind: "tabs", label: "Tabs", glyph: "\u2261", hint: "Pages to put bricks on", w: 320, h: 32 },
  { kind: "int_slider", label: "Whole number", glyph: "12", hint: "Slider over whole numbers", w: 230, h: 36 },
  { kind: "multi_select", label: "Multi-select", glyph: "\u2630", hint: "List with any number of options on", w: 200, h: 32 },
  { kind: "color_picker", label: "Colour", glyph: "\u25d1", hint: "Colour picker", w: 200, h: 32 },
  { kind: "status", label: "Status", glyph: "i", hint: "Text the cheat changes while it runs", w: 220, h: 24 },
];

const HANDLES: Handle[] = ["nw", "n", "ne", "e", "se", "s", "sw", "w"];

/** A colour as CSS. One that is not valid yet, while it is typed, is not drawn. */
function css(color: Rgba | null): string {
  return color ? `rgba(${color[0]}, ${color[1]}, ${color[2]}, ${(color[3] / 255).toFixed(3)})` : "inherit";
}

function color6(hex: string): string {
  const m = /^#?([0-9a-fA-F]{6})/.exec(hex);
  return m ? `#${m[1].toLowerCase()}` : "#000000";
}

/** Bricks copied in the builder. Kept here, they can be pasted into any template, also after
 *  the builder was left and opened again. */
let clipboard: { from: string; widgets: MenuWidget[] } = { from: "", widgets: [] };

const plural = (n: number, noun: string) => `${n} ${noun}${n === 1 ? "" : "s"}`;

function kindTitle(kind: MenuWidgetKind): string {
  return BRICKS.find((def) => def.kind === kind)?.label ?? kind;
}

export function menuBuilderView(app: App): HTMLElement {
  let templates: MenuTemplate[] = [];
  let broken: BrokenMenuTemplate[] = [];
  const doc = new MenuDocument();
  /** The ids of the selected bricks. */
  let selection: string[] = [];
  /** The ids of the bricks that go along with the selected ones, as drawn last. */
  let along: string[] = [];
  /** The pages open on the canvas while editing. Bricks on other pages are not drawn. */
  let pages: Pages = {};
  /** The menu being tried out, with what its controls hold, or null while editing. */
  let preview: MenuPreview | null = null;
  /** The key that was just bound, whose repeats while it is held must not edit the menu. */
  let boundKey = "";
  let painting = false;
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
  /** What the last build check found, which holds only for the menu as it was then. */
  let checked: { tag: EditTag; found: Diagnostic[] } | null = null;
  let checking = false;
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
  const previewNoteEl = h("p.hint");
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
    selection = [];
    pages = {};
    preview = null;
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
    if (checked && !doc.isCurrent(checked.tag)) checked = null;
    // The builder's own rules find most of the same problems.
    const known = new Set(problems.map((d) => JSON.stringify([d.widget, d.field, d.message])));
    problems.push(...(checked?.found ?? []).filter((d) => !known.has(JSON.stringify([d.widget, d.field, d.message]))));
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
    if (preview) { preview = null; renderAll(); }
    if (activePanel !== "inspector") showPanel("inspector");
    if (selection.length > 1 || (selection[0] ?? null) !== d.widget) select(d.widget === null ? [] : [d.widget]);
    const el = d.widget === null && d.field === "name"
      ? nameEl
      : fields.find((f) => f.widget === d.widget && f.field === d.field)?.el.querySelector<HTMLElement>("input, textarea, select");
    el?.focus();
  }

  // ----- templates -----

  function openTemplate(next: MenuTemplate | null, isDirty = false) {
    cancelDrag?.();
    doc.open(next, isDirty);
    selection = [];
    pages = {};
    preview = null;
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

  async function persist(showToast = true, keepHistory = false): Promise<boolean> {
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
      if (!doc.saved(saved, tag, keepHistory)) {
        if (!showToast && doc.template) toast("The menu was edited while it was being saved. Try again.", true);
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

  /** Has the workbench check the menu as a build would. It reads the saved file, so edits
   *  are saved first. What it finds is only shown: the menu and its history stay. */
  async function checkBuild() {
    if (checking || !doc.template) return;
    checking = true;
    renderToolbar();
    try {
      if ((doc.dirty || !isSaved(doc.template.id)) && !(await persist(false, true))) return;
      const tag = doc.tag();
      if (!tag || !doc.template) return;
      const { name } = doc.template;
      try {
        const { diagnostics } = await api.menuTemplateCheck(tag.id);
        if (!doc.isCurrent(tag)) {
          if (doc.template) toast(`"${name}" is not open as it was checked. Check it again.`, true);
          return;
        }
        checked = { tag, found: diagnostics };
        const errors = errorsIn(diagnostics).length;
        const warnings = diagnostics.length - errors;
        // With errors, the count of problems to fix is shown instead.
        statusText = errors ? "" : warnings ? `Ready to build, with ${plural(warnings, "warning")}` : "Ready to build";
        statusIsError = false;
        if (diagnostics.length) {
          // Problems are marked on the canvas and in the inspector while editing.
          preview = null;
          if (activePanel !== "inspector") showPanel("inspector");
        }
        renderAll();
      } catch (e) {
        if (doc.isCurrent(tag)) setError(`Not checked: ${errorText(e)}`);
        if (doc.template) toast(errorText(e), true);
      }
    } finally {
      checking = false;
      renderToolbar();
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
    selection = selection.filter((id) => widgetById(id));
    if (doc.template) reveal(doc.template, selection, pages);
    clearStatus();
    preview = null;
    renderAll();
  }
  const undo = () => step(doc.undo());
  const redo = () => step(doc.redo());

  function widgetById(id: string): MenuWidget | null {
    return doc.template?.widgets.find((w) => w.id === id) || null;
  }

  /** The selected brick, or null when there is none or more than one. */
  const onlySelected = () => (selection.length === 1 ? widgetById(selection[0]) : null);

  function select(ids: string[]) {
    selection = ids;
    if (doc.template) reveal(doc.template, ids, pages);
    renderCanvas();
    renderInspector();
  }

  /** Shows another page on the canvas. That is not an edit. */
  function turnTo(tabs: MenuWidget, name: string) {
    pages[tabs.id] = name;
    selection = selection.filter((id) => isOpen(doc.template!, widgetById(id)!, pages));
  }

  function addWidget(def: BrickDef, x: number, y: number) {
    if (!doc.template || preview) return;
    const before = clone(doc.template);
    const rect = dropRectAt(x, y, Math.min(def.w, doc.template.canvas.width), Math.min(def.h, doc.template.canvas.height), doc.template.canvas, snap);
    selection = [addTo(doc.template, def.kind, rect, pages).id];
    pushUndo(before);
    preview = null;
    renderCanvas();
    renderInspector();
    renderToolbar();
    renderTemplateList();
  }

  /** A place on the screen in logical canvas pixels, on the canvas or beside it. */
  function logicalPoint(clientX: number, clientY: number): { x: number; y: number } | null {
    if (!canvasEl || !doc.template) return null;
    const rect = canvasEl.getBoundingClientRect();
    if (!rect.width || !rect.height) return null;
    return {
      x: ((clientX - rect.left) * doc.template.canvas.width) / rect.width,
      y: ((clientY - rect.top) * doc.template.canvas.height) / rect.height,
    };
  }

  function pointInCanvas(clientX: number, clientY: number): { x: number; y: number } | null {
    const point = logicalPoint(clientX, clientY);
    if (!point || !doc.template) return null;
    const { width, height } = doc.template.canvas;
    return point.x < 0 || point.y < 0 || point.x > width || point.y > height ? null : point;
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
    if (ev.shiftKey && !handle) { beginMarquee(ev, widget.id); return; }
    canvasEl.focus({ preventScroll: true });
    if (!selection.includes(widget.id)) select([widget.id]);
    const startPoint = logicalPoint(ev.clientX, ev.clientY);
    if (!startPoint) return;
    const before = clone(doc.template);
    const wasDirty = doc.dirty;
    const start: Rect = { x: widget.x, y: widget.y, w: widget.w, h: widget.h };
    const ids = handle ? [widget.id] : selection;
    const moving = handle ? ids : withContents(before, ids).map((w) => w.id);
    let changed = false;
    /** Whether the bricks are somewhere else than where the drag began. */
    let away = false;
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
      // Every step starts over from the first, so bricks passed on the way are left alone.
      doc.template.widgets = clone(before.widgets);
      away = handle
        ? resizeWidget(doc.template, widget.id, applyResize(start, handle, dx, dy, doc.template.canvas, { snap, keepAspect: e.shiftKey && handle.length === 2 }), pages)
        : moveWidgets(doc.template, ids, dx, dy, snap ? widget.id : undefined, pages);
      if (!away && !changed) return;
      changed = true;
      for (const el of [...canvasEl?.children ?? []] as HTMLElement[]) {
        const id = el.dataset.id;
        const target = id !== undefined && moving.includes(id) ? widgetById(id) : null;
        if (target) el.replaceWith(renderWidget(target));
      }
      markDirty();
    };
    const onUp = () => {
      cleanup();
      if (away) pushUndo(before);
      else if (changed) doc.revert(before, wasDirty);
      else if (!handle) {
        selection = [widget.id];
        // A click on the name of a page opens it.
        const names = widget.kind === "tabs" ? widget.options ?? [] : [];
        const name = names[Math.floor(((startPoint.x - start.x) / start.w) * names.length)];
        if (name !== undefined) turnTo(widget, name);
      }
      renderEdit();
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

  /** Draws a selection box from a press on the canvas or beside it. With Shift the box adds
   *  to the selection and can start on a brick, and a press without a drag takes that brick
   *  in or out. */
  function beginMarquee(ev: PointerEvent, pressed: string | null = null) {
    if (!doc.template || !canvasEl || preview || ev.button !== 0) return;
    ev.preventDefault();
    canvasEl.focus({ preventScroll: true });
    const was = selection;
    const kept = ev.shiftKey ? selection : [];
    if (!ev.shiftKey && selection.length) select([]);
    const from = logicalPoint(ev.clientX, ev.clientY);
    if (!from) return;
    const boxEl = h("div.mb-marquee");
    let box: Rect | null = null;
    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      boxEl.remove();
      cancelDrag = null;
    };
    const onMove = (e: PointerEvent) => {
      const to = logicalPoint(e.clientX, e.clientY);
      if (!to || (!box && Math.hypot(e.clientX - ev.clientX, e.clientY - ev.clientY) < 4)) return;
      if (!box) canvasEl?.append(boxEl);
      box = rectBetween(from, to);
      for (const [side, size] of [["left", box.x], ["top", box.y], ["width", box.w], ["height", box.h]] as const) {
        boxEl.style[side] = `${size}px`;
      }
    };
    const onUp = () => {
      cleanup();
      if (box && doc.template) select([...new Set([...kept, ...bricksIn(doc.template, box, pages)])]);
      else if (pressed !== null) select(kept.includes(pressed) ? kept.filter((id) => id !== pressed) : [...kept, pressed]);
    };
    const onCancel = () => {
      cleanup();
      select(was);
    };
    cancelDrag = onCancel;
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
  }

  function renderEdit() {
    renderCanvas();
    renderInspector();
    renderToolbar();
    renderTemplateList();
  }

  /** Makes one undoable edit. Nothing is recorded when `apply` says it changed nothing. */
  function edit(apply: (template: MenuTemplate) => boolean) {
    if (!doc.template || preview) return;
    const before = clone(doc.template);
    if (!apply(doc.template)) return;
    pushUndo(before);
    renderEdit();
  }

  const duplicateSelected = () => edit((template) => {
    const added = duplicateWidgets(template, selection, pages);
    if (added.length) selection = added.map((w) => w.id);
    return added.length > 0;
  });

  const removeSelected = () => edit((template) => {
    if (!removeWidgets(template, selection)) return false;
    selection = [];
    return true;
  });

  const nudgeSelected = (dx: number, dy: number) => edit((template) => moveWidgets(template, selection, dx, dy, undefined, pages));

  function copySelected() {
    if (!doc.template || !selection.length) return;
    clipboard = { from: doc.template.id, widgets: copyWidgets(doc.template, selection) };
    renderToolbar();
    toast(`Copied ${plural(clipboard.widgets.length, "brick")}`);
  }

  const paste = () => edit((template) => {
    const { added, renamed, unlinked } = pasteWidgets(template, clipboard.widgets, clipboard.from, pages);
    if (!added.length) return false;
    selection = added.map((w) => w.id);
    reveal(template, selection, pages);
    const notes = [
      renamed.length && `Bind names already used here were changed: ${renamed.map(({ from, to }) => `${from} to ${to}`).join(", ")}`,
      unlinked && `${plural(unlinked, "brick")} lost a page or condition that is not in this menu`,
    ].filter(Boolean);
    if (notes.length) toast(notes.join(". "));
    return true;
  });

  function changeZ(delta: number) {
    if (!doc.template) return;
    const widget = onlySelected();
    if (!widget) return;
    const before = clone(doc.template);
    widget.z = clamp((widget.z ?? defaultZ(widget.kind)) + delta, -100, 100);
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
    canvasEl.style.backgroundColor = css(rgba(doc.template.style.background, doc.template.style.opacity));
    canvasEl.style.color = doc.template.style.text;
    canvasEl.style.borderRadius = `${doc.template.style.radius}px`;
    canvasEl.style.setProperty("--menu-panel", doc.template.style.panel);
    canvasEl.style.setProperty("--menu-text", doc.template.style.text);
    canvasEl.style.setProperty("--menu-accent", doc.template.style.accent);
    canvasEl.style.setProperty("--menu-radius", `${doc.template.style.radius}px`);
    stageEl.style.width = `${canvas.width * zoom}px`;
    stageEl.style.height = `${canvas.height * zoom}px`;
    canvasEl.classList.toggle("preview", !!preview);
    canvasEl.classList.toggle("no-grid", !snap || !!preview);
    canvasEl.classList.toggle("snapping", snap);

    along = preview ? [] : withContents(doc.template, selection).map((w) => w.id).filter((id) => !selection.includes(id));
    const { template } = doc;
    const children: (HTMLElement | null)[] = template.widgets
      .filter((widget) => (preview ? preview.shown(widget.id) : isOpen(template, widget, pages)))
      .map((widget) => renderWidget(widget));
    if (!doc.template.widgets.length) {
      children.push(h("div.mb-empty-hint", "Drag a brick from the left or click one to start."));
    }
    // Taking a focused control off the page blurs it, which is not someone leaving it.
    painting = true;
    clear(canvasEl, ...children);
    painting = false;
    paintProblems();
  }

  function renderWidget(widget: MenuWidget): HTMLElement {
    const { style } = doc.template!;
    const selected = !preview && selection.includes(widget.id);
    const layout = layoutWidget(widget, style);
    const { control } = layout;
    const own = preview?.value(widget.id) ?? startValue(widget);
    const at = (rect: Rect) => `left:${rect.x - widget.x}px;top:${rect.y - widget.y}px;width:${rect.w}px;height:${rect.h}px;`;
    const words = (rect: Rect | null, text: string, align: MenuAlign | null, color: Rgba | null) => rect &&
      h(`div.mb-part.a-${align ?? "left"}`, { style: `${at(rect)}color:${css(color)}` }, h("span", text));

    const boxed = widget.kind === "panel" || widget.kind === "group";
    const parts: (HTMLElement | null)[] = [
      control && h(`div.mb-part.mb-fill${layout.border ? ".bordered" : ""}`, {
        style: `${at(control)}background:${layout.fill ? css(layout.fill) : "none"};border-color:${css(layout.border)};border-radius:${boxed ? Math.max(style.radius, 2) : widget.kind === "separator" ? 0 : 3}px`,
      }),
      words(layout.label, widget.label.trim(), layout.align, layout.text),
      // A label without text would be impossible to find again on the canvas.
      widget.kind === "label" && !layout.label && !preview ? words(widget, "Label", layout.align, rgba(style.text, 0.4)) : null,
    ];
    const ink = rgba(style.text);
    if (widget.kind === "checkbox" && own === true) {
      parts.push(h("div.mb-part.a-center.mb-check", { style: `${at(control!)}background:${css(layout.mark)}` }, h("span", "\u2713")));
    } else if (isSlider(widget.kind)) {
      const value = Number(own);
      parts.push(
        words(layout.value, sliderText(widget, value), layout.valueAlign, ink),
        h("div.mb-part.mb-grab", { style: `${at(sliderGrab(control!, sliderRange(widget), value))}background:${css(layout.mark)}` }));
    } else if (widget.kind === "keybind") {
      parts.push(words(layout.value, preview?.listening === widget.id ? "press a key" : widget.mode === "always" ? "always" : String(own) || "None", layout.valueAlign, ink));
    } else if (widget.kind === "combo" || widget.kind === "multi_select") {
      parts.push(
        words(layout.value, Array.isArray(own) ? choiceText(widget.options ?? [], own) : String(own) || "None", layout.valueAlign, ink),
        words(comboArrow(control!), "\u25be", "center", layout.mark));
    } else if (widget.kind === "tabs") {
      const names = widget.options ?? [];
      const open = preview ? own : openPage(widget, pages);
      names.forEach((name, n) => {
        const { tab, line } = tabRects(control!, names.length, n);
        parts.push(
          name === open ? h("div.mb-part.mb-tab-line", { style: `${at(line)}background:${css(layout.mark)}` }) : null,
          words(tab, name, "center", layout.text));
      });
    } else if (widget.kind === "color_picker") {
      const swatch = swatchRect(control!);
      parts.push(swatch && h("div.mb-part.mb-colour", { style: `${at(swatch)}background:${css(rgba(String(own)))}` }));
    } else if (widget.kind === "status") {
      parts.push(words(layout.value, liveText(String(own), !!preview?.attached), layout.valueAlign, layout.mark));
    }
    const off = !!preview && !preview.enabled(widget.id);
    if (preview && isControl(widget.kind) && !off) {
      parts.push(...(widget.kind === "tabs"
        ? previewTabs(widget, at, control!)
        : [previewControl(widget, at(widget.kind === "checkbox" ? widget : control!), control!)]));
      if (preview.open === widget.id) parts.push(widget.kind === "color_picker" ? previewPicker(widget, control!) : previewList(widget, control!));
    }

    const z = widget.z ?? defaultZ(widget.kind);
    return h(`div.mb-widget.kind-${widget.kind}${selected ? ".selected" : along.includes(widget.id) ? ".along" : ""}${preview?.open === widget.id ? ".open" : ""}${off ? ".off" : ""}`, {
      style: `left:${widget.x}px;top:${widget.y}px;width:${widget.w}px;height:${widget.h}px;z-index:${z};`,
      "data-id": widget.id,
      "data-name": `${kindTitle(widget.kind)} \u00b7 ${widget.id}`,
      onpointerdown: (e: PointerEvent) => beginDrag(e, widget, null),
    },
      parts,
      selected && selection.length === 1 ? HANDLES.map((handle) => h(`div.mb-handle.h-${handle}`, {
        "data-handle": handle,
        onpointerdown: (e: PointerEvent) => beginDrag(e, widget, handle),
      })) : null);
  }

  // ----- preview -----
  // Everything here goes to `preview`, which holds its own copy. Nothing touches `doc`.

  /** Shows what a control now holds, and keeps the focus on it. */
  function paintPreview(id: string) {
    renderCanvas();
    renderInspector();
    const widget = [...canvasEl?.children ?? []].find((el) => (el as HTMLElement).dataset.id === id);
    (widget?.querySelector<HTMLElement>(".mb-control.current") ?? widget?.querySelector<HTMLElement>(".mb-control"))?.focus({ preventScroll: true });
  }

  function pressPreview(id: string, e: KeyboardEvent) {
    if (!preview || (e.repeat && e.code === boundKey)) return;
    const waiting = preview.listening === id;
    if (!waiting && (e.ctrlKey || e.metaKey || e.altKey)) return;
    if (!preview.press(id, e)) return;
    if (waiting && preview.listening !== id) boundKey = e.code;
    e.preventDefault();
    e.stopPropagation();
    paintPreview(id);
  }

  /** The names of the pages, each to be clicked. The arrow keys go from the open one. */
  function previewTabs(widget: MenuWidget, at: (rect: Rect) => string, control: Rect): HTMLElement[] {
    const names = widget.options ?? [];
    return names.map((name, n) => {
      const open = preview!.value(widget.id) === name;
      return h(`div.mb-control${open ? ".current" : ""}`, {
        style: at(tabRects(control, names.length, n).tab), role: "tab", tabindex: open ? "0" : "-1",
        "aria-selected": String(open), "aria-label": name,
        onclick: () => {
          preview?.choose(widget.id, name);
          paintPreview(widget.id);
        },
        onkeydown: (e: KeyboardEvent) => pressPreview(widget.id, e),
      });
    });
  }

  /** The open colour picker. Taking a colour only repaints what shows it, because drawing the
   *  picker again would end the drag in it. */
  function previewPicker(widget: MenuWidget, control: Rect): HTMLElement {
    const { id } = widget;
    const color = String(preview!.value(id));
    const swatch = h("input", { type: "color", value: color6(color), "aria-label": "Colour" }) as HTMLInputElement;
    const alpha = h("input", {
      type: "range", min: "0", max: "255", value: String(rgba(color)?.[3] ?? 255), "aria-label": "Opacity",
    }) as HTMLInputElement;
    const take = () => {
      preview?.pick(id, `${swatch.value}${Number(alpha.value).toString(16).padStart(2, "0")}`.toUpperCase());
      const shown = pop.parentElement?.querySelector<HTMLElement>(".mb-colour");
      if (shown) shown.style.background = css(rgba(String(preview?.value(id))));
      renderInspector();
    };
    swatch.addEventListener("input", take);
    alpha.addEventListener("input", take);
    const pop = h("div.mb-combo-list.mb-picker", {
      style: listStyle(widget, control),
      onkeydown: (e: KeyboardEvent) => {
        if (e.key !== "Escape") return;
        e.stopPropagation();
        preview?.dismiss();
        paintPreview(id);
      },
    }, swatch, alpha);
    return pop;
  }

  const listStyle = (widget: MenuWidget, control: Rect) =>
    `left:${control.x - widget.x}px;top:${control.y - widget.y + control.h}px;min-width:${control.w}px;color:${css(rgba(doc.template!.style.text))};background:${css(rgba(doc.template!.style.panel))};border-color:${css(rgba(doc.template!.style.accent, 0.45))}`;

  /** The part of a control that reacts, laid over what is drawn of it. */
  function previewControl(widget: MenuWidget, place: string, control: Rect): HTMLElement {
    const { id, kind } = widget;
    const value = preview!.value(id);
    const range = sliderRange(widget);
    const slides = isSlider(kind);
    const list = { role: "combobox", "aria-expanded": String(preview!.open === id), "aria-valuetext": Array.isArray(value) ? choiceText(widget.options ?? [], value) : value };
    const role = slides ? { role: "slider", "aria-valuemin": range.min, "aria-valuemax": range.max, "aria-valuenow": value } : {
      checkbox: { role: "checkbox", "aria-checked": String(value) },
      combo: list,
      multi_select: list,
    }[kind as string] ?? { role: "button" };
    return h("div.mb-control", {
      style: place, tabindex: "0", "aria-label": widget.label.trim() || id, ...role,
      onpointerdown: (e: PointerEvent) => { if (slides) startSlide(e, widget, control); },
      onclick: () => {
        if (!preview || slides) return;
        preview.click(id);
        paintPreview(id);
      },
      onkeydown: (e: KeyboardEvent) => pressPreview(id, e),
      onblur: () => {
        if (painting || preview?.listening !== id) return;
        preview.dismiss();
        renderCanvas();
        // The press that took the focus may be on a button in the inspector. Drawing that
        // again now would lose its click.
        previewNoteEl.hidden = true;
      },
    });
  }

  function previewList(widget: MenuWidget, control: Rect): HTMLElement {
    const chosen = preview!.value(widget.id);
    const several = Array.isArray(chosen);
    const isOn = (option: string) => (several ? chosen.includes(option) : option === chosen);
    return h("div.mb-combo-list", {
      role: "listbox", "aria-multiselectable": several ? "true" : undefined, style: listStyle(widget, control),
    }, (widget.options ?? []).map((option, n) => h(`div.mb-combo-option${isOn(option) ? ".on" : ""}${several && preview!.cursor === n ? ".at" : ""}`, {
      role: "option", "aria-selected": String(isOn(option)),
      onclick: () => {
        preview?.choose(widget.id, option);
        paintPreview(widget.id);
      },
    }, several ? h("span.mb-tick", isOn(option) ? "\u2713" : "") : null, option)));
  }

  function startSlide(ev: PointerEvent, widget: MenuWidget, control: Rect) {
    if (!preview || ev.button !== 0) return;
    const used = preview;
    const stop = () => {
      window.removeEventListener("pointermove", slide);
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
      cancelDrag = null;
    };
    const slide = (e: PointerEvent) => {
      // The preview may have ended while the button was held.
      if (preview !== used) { stop(); return; }
      const point = logicalPoint(e.clientX, e.clientY);
      if (!point) return;
      used.slide(widget.id, sliderAt(control, sliderRange(widget), point.x));
      paintPreview(widget.id);
    };
    cancelDrag = stop;
    window.addEventListener("pointermove", slide);
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
    ev.preventDefault();
    slide(ev);
  }

  /** A press outside an open list, or outside a keybind waiting for its key, ends that. */
  function dismissPreview(target: Element) {
    const busy = preview?.open ?? preview?.listening;
    if (!preview || !busy || target.closest<HTMLElement>(".mb-widget")?.dataset.id === busy) return;
    preview.dismiss();
    renderCanvas();
    renderInspector();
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
        disabled: !doc.template || loading || !!loadError || !!preview,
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
      disabled: !doc.template || !!preview,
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
        h("div.mb-tool-group",
          button("Paste", paste, !clipboard.widgets.length || !!preview, "btn-quiet", "Paste the copied bricks (Ctrl+V)")),
        h("div.mb-tool-group.mb-tool-grow",
          button(preview ? "Exit preview" : "Preview", () => {
            cancelDrag?.();
            preview = preview || !doc.template ? null : new MenuPreview(doc.template);
            if (preview) selection = [];
            renderAll();
          }, false, preview ? "btn-line" : "btn-quiet", "Try the menu's controls without changing it")),
        h("div.mb-tool-group",
          button("Duplicate", () => void duplicateTemplate(), false, "btn-line", "Duplicate this template"),
          button("Delete", () => void deleteTemplate(), false, "btn-line", "Delete this template"),
          button(checking ? "Checking\u2026" : "Check build", () => void checkBuild(), checking || loading, "btn-line", "Save, then check that this menu can be built"),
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
        if (preview) dismissPreview(e.target as Element);
        else if (e.target === canvasEl) beginMarquee(e);
      },
    });
    stageEl = h("div.mb-stage", canvasEl);
    clear(workspaceEl,
      h("div.mb-viewport", {
        onpointerdown: (e: PointerEvent) => {
          const el = e.currentTarget as HTMLElement;
          const onScrollbar = e.target === el && (e.offsetX >= el.clientWidth || e.offsetY >= el.clientHeight);
          if (!onScrollbar && (e.target === el || e.target === stageEl)) beginMarquee(e);
        },
      }, stageEl),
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
    select.value = labelAlign(widget);
    return h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Align"), select);
  }

  /** A keybind's key, typed by name or taken from the next key pressed. */
  function keyField(widget: MenuWidget, commit: (key: string) => void): HTMLElement {
    const note = h("span.hint.mb-key-note");
    const input = h("input.mono", { type: "text", value: widget.key || "", placeholder: "F1", spellcheck: "false", oninput: () => {
      setKey(widget, input.value);
      markDirty();
      renderCanvas();
    } }) as HTMLInputElement;
    input.addEventListener("change", () => {
      const key = canonicalKey(input.value);
      if (!key || key === widget.key) return;
      setKey(widget, key);
      input.value = key;
      renderCanvas();
    });
    liveUndo(input, renderToolbar);

    let listening = false;
    const listen = (on: boolean) => {
      listening = on;
      listenButton.textContent = on ? "Press a key\u2026" : "Set by key press";
      listenButton.classList.toggle("on", on);
      note.textContent = on ? "Esc keeps the current key. A mouse button is typed, such as MOUSE4." : "";
    };
    const listenButton = h("button.btn.btn-line.btn-small.mb-listen", {
      type: "button",
      onclick: () => {
        listen(!listening);
        if (listening) listenButton.focus();
      },
      onblur: () => listen(false),
      onkeydown: (e: KeyboardEvent) => {
        if (!listening) return;
        e.preventDefault();
        e.stopPropagation();
        const found = captureKey(e);
        if (found.kind === "waiting") {
          if (found.message) note.textContent = found.message;
          return;
        }
        listen(false);
        if (found.kind !== "bound") return;
        boundKey = e.code;
        if (found.key !== widget.key || widget.default !== undefined) commit(found.key);
      },
    });
    listen(false);
    return marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Default key"), h("div.mb-key-row", input, listenButton), note), widget.id, "key");
  }

  function keyModeField(widget: MenuWidget, commit: (apply: () => void) => void): HTMLElement {
    const select = h("select", {
      onchange: () => commit(() => {
        // Without a mode a keybind is held.
        if (select.value === "hold") delete widget.mode;
        else widget.mode = select.value as MenuKeyMode;
      }),
    },
      h("option", { value: "hold" }, "On while held"),
      h("option", { value: "toggle" }, "Each press switches it"),
      h("option", { value: "always" }, "Always on")) as HTMLSelectElement;
    select.value = widget.mode ?? "hold";
    return marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Mode"), select), widget.id, "mode");
  }

  function actionField(widget: MenuWidget, commit: (apply: () => void) => void): HTMLElement {
    const select = h("select", {
      onchange: () => commit(() => {
        if (select.value) widget.action = select.value as MenuAction;
        else delete widget.action;
      }),
    },
      h("option", { value: "" }, "None"),
      h("option", { value: "close" }, "Close the menu"),
      h("option", { value: "reset" }, "Reset settings"),
      h("option", { value: "save" }, "Save settings"),
      h("option", { value: "load" }, "Load settings")) as HTMLSelectElement;
    select.value = widget.action ?? "";
    return marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Action"), select), widget.id, "action");
  }

  /** The name the cheat's code reads this brick by. */
  function bindField(widget: MenuWidget): HTMLElement {
    return marked(textField("Bind name", widget.bind ?? "", (value) => {
      if (value.trim()) widget.bind = value.trim();
      else delete widget.bind;
      markDirty();
    }, "Such as aim_enabled"), widget.id, "bind");
  }

  /** The brick's name in the file, which pages, conditions, and saved settings go by. */
  function idField(widget: MenuWidget): HTMLElement {
    const { id } = widget;
    const input = h("input.mono", { type: "text", value: id, spellcheck: "false", onchange: () => {
      let wrong: string | null = null;
      edit((template) => {
        const next = input.value.trim();
        wrong = renameWidget(template, id, next);
        if (wrong || next === id) return false;
        selection = [next];
        if (pages[id] !== undefined) pages[next] = pages[id];
        return true;
      });
      if (wrong) toast(wrong, true);
      renderInspector();
    } }) as HTMLInputElement;
    return marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Id"), input), id, "id");
  }

  /** A drop-down for a link. `current` may be something none of the choices stands for. */
  function choice(name: string, choices: [string, string][], current: string, other: string, onPick: (key: string) => void): HTMLElement {
    const known = choices.some(([key]) => key === current);
    const select = h("select", {
      "aria-label": name,
      onchange: () => { if (known || select.value !== current) onPick(select.value); },
    }, [...choices, ...(known ? [] : [[current, other]])].map(([key, text]) => h("option", { value: key }, text))) as HTMLSelectElement;
    select.value = current;
    return select;
  }

  /** The page of the selected bricks, and when they are shown and enabled. For a group this
   *  goes for what is in it as well. */
  function linkFields(template: MenuTemplate): HTMLElement[] {
    const ids = selection;
    const only = onlySelected();
    const group = only?.kind === "group";
    const inside = withContents(template, ids);
    const field = (name: string, key: "page" | "visible_when" | "enabled_when", ...parts: (HTMLElement | null)[]) => {
      const el = h("div.mb-prop.mb-prop-wide", h("span.mb-prop-name", name), parts);
      return only ? marked(el, only.id, key) : el;
    };
    const out: HTMLElement[] = [];

    const page = linkOf(template, ids, "page");
    const tabs = linkChoices(template, ids, "page", ["tabs"]);
    if (tabs.length || page) {
      const key = (to: MenuPage) => JSON.stringify([to.tabs, to.name]);
      const choices = tabs.flatMap((t) => (t.options ?? []).map((name): [string, string] =>
        [key({ tabs: t.id, name }), tabs.length > 1 ? `${name} (${t.id})` : name]));
      out.push(field("Page", "page", choice("Page", [["", "Every page"], ...choices],
        !page ? "" : page === "mixed" ? page : key(page), page === "mixed" ? "Different pages" : `${page?.name} (missing)`,
        (picked) => edit((t) => {
          const [on, name] = picked ? JSON.parse(picked) as [string, string] : [];
          if (!setPage(t, ids, on === undefined ? undefined : { tabs: on, name: name! })) return false;
          reveal(t, ids, pages);
          return true;
        }))));
    }

    const when = (name: string, key: "visible_when" | "enabled_when", note: string) => {
      const current = linkOf(template, ids, key);
      const controls = linkChoices(template, ids, key, CONDITION_KINDS);
      const set = (to: MenuCondition | undefined) => edit((t) => setCondition(t, ids, key, to));
      const asked = current && current !== "mixed" && current.attached == null ? controls.find((w) => w.id === current.control) : undefined;
      const from = !current ? "" : current === "mixed" ? "mixed" : asked ? `control:${asked.id}`
        : current.control == null && current.attached != null && current.is == null ? `attached:${current.attached}` : "broken";
      const source = choice(name, [
        ["", "Always"], ["attached:true", "Game is attached"], ["attached:false", "Game is not attached"],
        ...controls.map((w): [string, string] => [`control:${w.id}`, w.label.trim() ? `${w.label.trim()} (${w.id})` : w.id]),
      ], from, from === "mixed" ? "Different conditions" : "Broken condition", (picked) => {
        const control = controls.find((w) => `control:${w.id}` === picked);
        if (!control) set(picked ? { attached: picked === "attached:true" } : undefined);
        else if (control.kind === "combo" || control.kind === "tabs") set({ control: control.id, is: control.options?.[0] });
        else set({ control: control.id });
      });
      let value: HTMLElement | null = null;
      if (asked && current && current !== "mixed") {
        const listed = !["checkbox", "keybind"].includes(asked.kind);
        const options = (asked.options ?? []).map((option): [string, string] => [`is:${option}`, asked.kind === "multi_select" ? `has ${option} on` : `is ${option}`]);
        const choices: [string, string][] = !listed ? [["true", "is on"], ["false", "is off"]]
          : asked.kind === "multi_select" ? [["", "has any option on"], ...options] : options;
        const now = listed ? (current.is == null ? "" : `is:${current.is}`) : String(current.is ?? true);
        value = choice(`${name}, value`, choices, now, current.is == null ? "Choose an option" : `is ${current.is} (missing)`, (picked) => {
          const is = !listed ? picked === "true" : picked ? picked.slice(3) : undefined;
          set(is === undefined ? { control: asked.id } : { control: asked.id, is });
        });
      }
      return field(name, key, source, value, note ? h("span.hint", note) : null);
    };
    const own = group && only.visible_when ? inside.filter((w) => w !== only && !same(w.visible_when, only.visible_when)).length : 0;
    out.push(when("Shown when", "visible_when", own ? `${plural(own, "brick")} in the group ${own === 1 ? "has" : "have"} another condition` : ""));
    if (inside.some((w) => isControl(w.kind)) || only?.enabled_when != null) {
      out.push(when(group ? "Contents enabled when" : "Enabled when", "enabled_when", ""));
    }
    return out;
  }

  /** The colour a picker starts with. */
  function startColorField(widget: MenuWidget): HTMLElement {
    const color = () => String(startValue(widget));
    const swatch = h("input.mb-swatch", { type: "color", value: color6(color()), "aria-label": "Starting colour" }) as HTMLInputElement;
    const text = h("input.mono", { type: "text", value: color(), spellcheck: "false", "aria-label": "Starting colour as text" }) as HTMLInputElement;
    const take = (value: string) => {
      if (value) widget.default = value;
      else delete widget.default;
      markDirty();
      renderCanvas();
    };
    swatch.addEventListener("input", () => {
      // The alpha stays; the box picks only the colour.
      text.value = swatch.value + (isHexColor(color()) ? color().slice(7) : "");
      take(text.value);
    });
    text.addEventListener("input", () => {
      take(text.value.trim());
      if (isHexColor(text.value.trim())) swatch.value = color6(text.value.trim());
    });
    liveUndo(swatch);
    liveUndo(text);
    return marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Starting colour"), h("div.mb-color-row", swatch, text)), widget.id, "default");
  }

  function renderWidgetInspector(widget: MenuWidget) {
    if (!doc.template) return;
    const commitRect = (patch: Partial<Rect>) => {
      if (!doc.template) return;
      const { x = widget.x, y = widget.y } = patch;
      // A place moves what a group holds along with it; a size does not.
      edit((template) => ("w" in patch || "h" in patch
        ? resizeWidget(template, widget.id, clampRect({ x, y, w: widget.w, h: widget.h, ...patch }, template.canvas), pages)
        : moveWidgets(template, [widget.id], x - widget.x, y - widget.y, undefined, pages)));
      // A number that was not taken gives way to the one in use.
      renderInspector();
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
      idField(widget),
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
    if (isSlider(widget.kind)) {
      const fine = widget.kind === "slider" ? 0.1 : 1;
      parts.push(h("div.mb-prop-grid",
        sliderField("Min", widget, "min", 1),
        sliderField("Max", widget, "max", 1),
        sliderField("Step", widget, "step", fine),
        sliderField("Default", widget, "default", fine)));
    }
    if (widget.kind === "color_picker") parts.push(startColorField(widget));
    if (widget.kind === "status") {
      parts.push(marked(textField("Starting text", String(startValue(widget)), (value) => {
        if (value) widget.default = value;
        else delete widget.default;
        markDirty();
        renderCanvas();
      }, "Whether a game is attached"), widget.id, "default"));
    }
    // A field the brick's kind has no use for is offered only to take away what is in it.
    if (widget.kind === "keybind") parts.push(keyField(widget, (key) => commitValue(() => setKey(widget, key))));
    if (widget.kind === "keybind" || widget.mode != null) parts.push(keyModeField(widget, commitValue));
    if (widget.kind === "button" || widget.action != null) parts.push(actionField(widget, commitValue));
    if (canBind(widget.kind) || widget.bind != null) parts.push(bindField(widget));
    if (widget.kind === "combo" || widget.kind === "tabs" || widget.kind === "multi_select") {
      const paged = widget.kind === "tabs";
      const options = widget.options || [];
      const optionsArea = h("textarea.mono.mb-options", {
        spellcheck: "false",
        value: options.join("\n"),
        rows: "4",
        placeholder: paged ? "One page per line" : "One option per line",
      }) as HTMLTextAreaElement;
      optionsArea.addEventListener("change", () => {
        if (!doc.template) return;
        const before = clone(doc.template);
        const renamed = setOptions(doc.template, widget, optionsArea.value);
        if (pages[widget.id] !== undefined) pages[widget.id] = renamed.get(pages[widget.id]) ?? pages[widget.id];
        pushUndo(before);
        renderCanvas();
        renderInspector();
        renderToolbar();
      });
      parts.push(marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", paged ? "Pages (one per line)" : "Options (one per line)"), optionsArea), widget.id, "options"));
      if (widget.kind === "multi_select") {
        const on = startValue(widget) as string[];
        parts.push(marked(h("div.mb-prop.mb-prop-wide", h("span.mb-prop-name", "On at the start"), options.map((option) =>
          h("label.switch.mb-switch", h("input", {
            type: "checkbox", checked: on.includes(option),
            onchange: () => commitValue(() => { widget.default = options.filter((name) => on.includes(name) !== (name === option)); }),
          }), h("span", option)))), widget.id, "default"));
      } else {
        const defaultSelect = h("select", {
          onchange: (e: Event) => {
            commitValue(() => { widget.default = (e.target as HTMLSelectElement).value; });
          },
        }, options.map((option) => h("option", { value: option }, option))) as HTMLSelectElement;
        defaultSelect.value = typeof widget.default === "string" && options.includes(widget.default) ? widget.default : options[0] || "";
        parts.push(marked(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", paged ? "Page open at the start" : "Default option"), defaultSelect), widget.id, "default"));
      }
      if (paged) {
        const shown = h("select", { onchange: () => {
          turnTo(widget, shown.value);
          renderCanvas();
          renderInspector();
        } }, options.map((option) => h("option", { value: option }, option))) as HTMLSelectElement;
        shown.value = openPage(widget, pages) ?? "";
        parts.push(h("label.mb-prop.mb-prop-wide", h("span.mb-prop-name", "Page on the canvas"), shown));
      }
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
    parts.push(...linkFields(doc.template));
    parts.push(h("div.mb-prop-grid",
      marked(numberField("Z order", widget.z ?? defaultZ(widget.kind), (v) => commitValue(() => { widget.z = clamp(Math.round(v), -100, 100); }), 1, -100, 100), widget.id, "z"),
      h("div.mb-prop-actions",
        h("button.btn.btn-quiet.btn-small", { type: "button", title: "Send backward", onclick: () => changeZ(-1) }, "\u2193"),
        h("button.btn.btn-quiet.btn-small", { type: "button", title: "Bring forward", onclick: () => changeZ(1) }, "\u2191"))));
    parts.push(h("div.mb-inspector-actions",
      selectionActions()));
    clear(inspectorEl, ...parts);
  }

  const selectionActions = () => [
    h("button.btn.btn-line.btn-small", { type: "button", onclick: duplicateSelected, title: "Duplicate (Ctrl+D)" }, "Duplicate"),
    h("button.btn.btn-line.btn-small", { type: "button", onclick: copySelected, title: "Copy (Ctrl+C), to paste here or in another template" }, "Copy"),
    h("button.btn.btn-line.btn-small", { type: "button", onclick: removeSelected, title: "Delete (Del)" }, "Remove"),
  ];

  function renderSelectionInspector(template: MenuTemplate) {
    // What is in a selected group moves with it, so it does not line up by itself.
    const blocks = outermost(template, selection).length;
    const tool = (text: string, title: string, least: number, apply: (template: MenuTemplate) => boolean) =>
      h("button.btn.btn-line.btn-small", { type: "button", title, disabled: blocks < least, onclick: () => edit(apply) }, text);
    const align = (text: string, edge: AlignEdge, title: string) =>
      tool(text, title, 2, (t) => alignWidgets(t, selection, edge, pages));
    clear(inspectorEl,
      h("div.mb-inspector-title", h("span.mb-inspector-kind", plural(selection.length, "brick"))),
      h("div.mb-inspector-subhead", "Align"),
      h("div.mb-align",
        align("Left", "left", "Line up the left edges"),
        align("Center", "center", "Line up the middles from left to right"),
        align("Right", "right", "Line up the right edges"),
        align("Top", "top", "Line up the top edges"),
        align("Middle", "middle", "Line up the middles from top to bottom"),
        align("Bottom", "bottom", "Line up the bottom edges")),
      h("div.mb-inspector-subhead", "Distribute"),
      h("div.mb-prop-grid",
        tool("Across", "Make the gaps from left to right equal", 3, (t) => distributeWidgets(t, selection, "x", pages)),
        tool("Down", "Make the gaps from top to bottom equal", 3, (t) => distributeWidgets(t, selection, "y", pages))),
      linkFields(template),
      h("div.mb-inspector-actions", selectionActions()));
  }

  function renderTemplateInspector() {
    if (!doc.template) {
      clear(inspectorEl, h("div.hint", "Select a saved template to inspect its canvas and style."));
      return;
    }
    const commitCanvas = (key: "width" | "height", raw: number) => {
      if (!doc.template) return;
      const before = clone(doc.template);
      if (!resizeCanvas(doc.template, key, raw, pages)) { renderInspector(); return; }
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

  /** Something outside the menu that its conditions ask about, to be switched by hand. */
  function simulate(label: string, on: boolean, change: (on: boolean) => void): HTMLElement {
    const box = h("input", { type: "checkbox", checked: on, onchange: () => {
      change(box.checked);
      renderCanvas();
      renderInspector();
    } }) as HTMLInputElement;
    return h("label.switch.mb-switch.mb-simulate", box, h("span", label));
  }

  function fillInspector() {
    inspectorHintEl.textContent = preview ? "Preview" : selection.length > 1 ? "Bricks" : selection.length ? "Brick" : "Template";
    if (!doc.template || loading || loadError) {
      clear(inspectorEl, h("div.hint", loading ? "Loading\u2026" : "No template selected."));
      return;
    }
    if (preview) {
      const states = preview.states();
      previewNoteEl.hidden = !preview.listening;
      previewNoteEl.textContent = preview.message || "Press a key, or Esc to keep the current one.";
      clear(inspectorEl,
        h("div.mb-inspector-title", h("span.mb-inspector-kind", "Preview"), h("span.mono.mute", plural(states.length, "control"))),
        h("p.hint", "Use the controls on the canvas. Nothing here changes the template."),
        simulate("Game attached", preview.attached, (on) => preview?.setAttached(on)),
        preview.switches().map(({ id, label, on }) => simulate(`${label} is on`, on, (to) => preview?.setActive(id, to))),
        h("dl.mb-states", states.map(({ label, text }) => h("div", h("dt", label), h("dd.mono", text)))),
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => { preview?.reset(); renderCanvas(); renderInspector(); } }, "Reset controls"),
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => { preview = null; renderAll(); } }, "Exit preview"),
        // Last, so that hiding it moves neither button from under the pointer.
        previewNoteEl);
      return;
    }
    const widget = onlySelected();
    if (widget) renderWidgetInspector(widget);
    else if (selection.length > 1) renderSelectionInspector(doc.template);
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
    if (!e.repeat) boundKey = "";
    else if (e.code === boundKey) { e.preventDefault(); return; }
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
    // A drag has to end before anything else changes the menu.
    if (cancelDrag) return;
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
      duplicateSelected();
    } else if (mod && e.key.toLowerCase() === "c") {
      // Text marked elsewhere on the page is copied as usual.
      if (!selection.length || window.getSelection?.()?.toString()) return;
      e.preventDefault();
      copySelected();
    } else if (mod && e.key.toLowerCase() === "v") {
      e.preventDefault();
      paste();
    } else if ((e.key === "Delete" || e.key === "Backspace") && selection.length) {
      e.preventDefault();
      removeSelected();
    } else if (selection.length && ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(e.key)) {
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
