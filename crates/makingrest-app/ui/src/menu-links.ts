// What a brick says about other bricks: the page it is on, and when it is shown or enabled.
// The checks are those of `menu/links.rs` in makingrest-wbcore, and both are tested against
// fixtures/menu/diagnostics-2.json. No page here, so Node's test runner covers it.
import type { MenuCondition, MenuTemplate, MenuWidget, MenuWidgetKind } from "./api";

/** Whether the user can change or click a brick of this kind. */
export function isControl(kind: MenuWidgetKind): boolean {
  return !["label", "separator", "group", "panel", "status"].includes(kind);
}

/** The kinds a condition can ask about. */
export const CONDITION_KINDS: readonly MenuWidgetKind[] = ["checkbox", "keybind", "combo", "tabs", "multi_select"];

export type LinkField = "page" | "visible_when" | "enabled_when";

export function widgetIn(template: MenuTemplate, id: string): MenuWidget | undefined {
  return template.widgets.find((w) => w.id === id);
}

export const same = (a: unknown, b: unknown) => JSON.stringify(a ?? null) === JSON.stringify(b ?? null);

const hasOption = (widget: MenuWidget, name: unknown) => typeof name === "string" && !!widget.options?.includes(name);

/** Whether following every link from `from` arrives at `to`, or starts there. */
export function dependsOn(template: MenuTemplate, from: string, to: string): boolean {
  const waiting = [from];
  const seen = new Set<string>();
  for (let id = waiting.pop(); id !== undefined; id = waiting.pop()) {
    if (id === to) return true;
    if (seen.has(id)) continue;
    seen.add(id);
    const widget = widgetIn(template, id);
    for (const next of [widget?.page?.tabs, widget?.visible_when?.control, widget?.enabled_when?.control]) {
      if (next != null) waiting.push(next);
    }
  }
  return false;
}

// ----- rules -----

type Report = (field: string, message: string) => void;

export function checkLinks(widget: MenuWidget, template: MenuTemplate, error: Report) {
  const { id, kind, page } = widget;
  if (page != null) {
    const tabs = linked(widget, "page", page.tabs, template, error);
    if (tabs && tabs.kind !== "tabs") error("page", `page of \`${id}\` names ${tabs.kind} \`${page.tabs}\`, which is not tabs`);
    else if (tabs && !hasOption(tabs, page.name)) {
      error("page", `page of \`${id}\` is \`${page.name}\`, which is not one of the pages of \`${page.tabs}\``);
    }
  }
  if (widget.visible_when != null) checkCondition(widget, "visible_when", widget.visible_when, template, error);
  if (widget.enabled_when != null) {
    if (isControl(kind)) checkCondition(widget, "enabled_when", widget.enabled_when, template, error);
    else error("enabled_when", `${kind} \`${id}\` has nothing to enable`);
  }
}

function checkCondition(widget: MenuWidget, field: string, when: MenuCondition, template: MenuTemplate, error: Report) {
  const { id } = widget;
  if ((when.control == null) === (when.attached == null)) {
    error(field, `${field} of \`${id}\` needs either \`control\` or \`attached\``);
    return;
  }
  if (when.control == null) {
    if (when.is != null) error(field, `${field} of \`${id}\` uses \`is\`, which only goes with \`control\``);
    return;
  }
  const control = linked(widget, field, when.control, template, error);
  if (!control) return;
  const { kind } = control;
  let wanted: string;
  if (kind === "checkbox" || kind === "keybind") {
    if (when.is == null || typeof when.is === "boolean") return;
    wanted = "true or false for";
  } else if (CONDITION_KINDS.includes(kind)) {
    if (hasOption(control, when.is) || (kind === "multi_select" && when.is == null)) return;
    wanted = "one of the options of";
  } else {
    error(field, `${field} of \`${id}\` names ${kind} \`${when.control}\`, which cannot be used in a condition`);
    return;
  }
  error(field, `${field} of \`${id}\` needs \`is\` to be ${wanted} ${kind} \`${when.control}\``);
}

/** The brick that `field` names, unless it is missing or leads back to where it began. */
function linked(widget: MenuWidget, field: string, other: string, template: MenuTemplate, error: Report): MenuWidget | undefined {
  const { id } = widget;
  const found = widgetIn(template, other);
  if (!found) {
    error(field, `${field} of \`${id}\` names \`${other}\`, which is not in this menu`);
  } else if (dependsOn(template, other, id)) {
    error(field, `${field} of \`${id}\` is circular: \`${id}\` depends on itself through \`${other}\``);
    return undefined;
  }
  return found;
}

// ----- pages -----

/** The page last opened of each tabs brick, by its id. One not in here is on its first page. */
export type Pages = Record<string, string>;

export function openPage(tabs: MenuWidget, pages: Pages = {}): string | undefined {
  return [pages[tabs.id], tabs.default].find((name): name is string => hasOption(tabs, name)) ?? tabs.options?.[0];
}

/** The pages a brick is on, from its own outwards. A page that does not exist ends the list. */
function pagesOf(template: MenuTemplate, widget: MenuWidget): { tabs: MenuWidget; name: string }[] {
  const found: { tabs: MenuWidget; name: string }[] = [];
  let at: MenuWidget | undefined = widget;
  while (at?.page) {
    const { tabs: id, name }: { tabs: string; name: string } = at.page;
    const tabs = widgetIn(template, id);
    if (tabs?.kind !== "tabs" || !hasOption(tabs, name) || found.some((page) => page.tabs === tabs)) break;
    found.push({ tabs, name });
    at = tabs;
  }
  return found;
}

/** Whether a brick is on the pages that are open. One on a page that does not exist is, so
 *  that it can be found and mended. */
export function isOpen(template: MenuTemplate, widget: MenuWidget, pages: Pages = {}): boolean {
  return pagesOf(template, widget).every(({ tabs, name }) => openPage(tabs, pages) === name);
}

/** Opens the pages these bricks are on. */
export function reveal(template: MenuTemplate, ids: string[], pages: Pages) {
  for (const id of ids) {
    const widget = widgetIn(template, id);
    if (widget) for (const { tabs, name } of pagesOf(template, widget)) pages[tabs.id] = name;
  }
}

/** Whether `other` is seen whenever `widget` is, as far as pages go. */
export function sharesPage(template: MenuTemplate, widget: MenuWidget, other: MenuWidget): boolean {
  return !other.page || same(widget.page, other.page)
    || pagesOf(template, widget).some(({ tabs, name }) => tabs.id === other.page!.tabs && name === other.page!.name);
}

// ----- keeping links up to date -----

/** Sets or takes away one link. False, changing nothing, when the brick would depend on itself. */
export function setLink<F extends LinkField>(template: MenuTemplate, widget: MenuWidget, field: F, value: MenuWidget[F]): boolean {
  if (value == null) { delete widget[field]; return true; }
  const other = "tabs" in value ? value.tabs : (value as MenuCondition).control;
  if (other != null && dependsOn(template, other, widget.id)) return false;
  widget[field] = JSON.parse(JSON.stringify(value));
  return true;
}

/** Passes the id of every brick that `widget` names through `to`. A link whose id becomes
 *  undefined is taken away. True when one was. */
export function relink(widget: MenuWidget, to: (id: string) => string | undefined): boolean {
  let lost = false;
  if (widget.page) {
    const tabs = to(widget.page.tabs);
    if (tabs === undefined) { delete widget.page; lost = true; }
    else widget.page.tabs = tabs;
  }
  for (const field of ["visible_when", "enabled_when"] as const) {
    const when = widget[field];
    if (when?.control == null) continue;
    const control = to(when.control);
    if (control === undefined) { delete widget[field]; lost = true; }
    else when.control = control;
  }
  return lost;
}

/** Takes away the links to bricks that were removed. What was on a page of removed tabs goes to
 *  the page the tabs were on. */
export function unlink(template: MenuTemplate, gone: MenuWidget[]) {
  const removed = (id: string) => (widgetIn(template, id) ? undefined : gone.find((w) => w.id === id));
  for (const widget of template.widgets) {
    for (let n = 0; n < gone.length && widget.page; n += 1) {
      const tabs = removed(widget.page.tabs);
      if (!tabs) break;
      if (tabs.page) widget.page = { ...tabs.page };
      else delete widget.page;
    }
    relink(widget, (id) => (removed(id) ? undefined : id));
  }
}

/** Follows options of a brick that got other names. */
export function relinkOptions(template: MenuTemplate, id: string, renamed: Map<string, string>) {
  for (const { page, visible_when, enabled_when } of template.widgets) {
    if (page?.tabs === id) page.name = renamed.get(page.name) ?? page.name;
    for (const when of [visible_when, enabled_when]) {
      if (when?.control === id && typeof when.is === "string") when.is = renamed.get(when.is) ?? when.is;
    }
  }
}
