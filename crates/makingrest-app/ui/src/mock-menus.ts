// The menu commands of the ?mock=1 preview: a template store in memory, checked by the same
// rules as the workbench, and an AI helper that gives the same answer to the same request.
import type { MenuAiRequest, MenuAiResult, MenuTemplate, MenuWidget, MenuWidgetKind } from "./api";
import { canonicalKey } from "./menu-keys.ts";
import { addWidget, blankTemplate, clone, errorsIn, slugify, uniqueBind, uniqueTemplateId, validateTemplate } from "./menu-model.ts";

/** What each command is called with, as api.ts sends it. */
interface Args { id: string; name: string | null; template: MenuTemplate; request: MenuAiRequest; }

type Brick = Partial<MenuWidget> & Pick<MenuWidget, "id" | "kind" | "label">;
interface Design { asked: RegExp; name: string; reply: string; bricks: Brick[]; }

const on = (name: string) => ({ page: { tabs: "pages", name } });

/** Whole menus, for requests such as the helper's starters. The first that matches is used. */
const DESIGNS: Design[] = [
  {
    asked: /\b(item|loot|filter)/i, name: "Item ESP", reply: "Built an item ESP menu with a loot filter and a range.",
    bricks: [
      { id: "title", kind: "label", label: "Item ESP" },
      { id: "items-on", kind: "checkbox", label: "Show items", default: true, bind: "items_enabled" },
      { id: "loot", kind: "multi_select", label: "Loot", options: ["Weapons", "Ammo", "Armor"], default: ["Weapons"], bind: "loot_filter", enabled_when: { control: "items-on" } },
      { id: "range", kind: "int_slider", label: "Range", min: 0, max: 500, step: 10, default: 150, bind: "item_range", enabled_when: { control: "items-on" } },
      { id: "item-color", kind: "color_picker", label: "Item colour", default: "#FFCC40", bind: "item_color" },
    ],
  },
  {
    asked: /\b(aim|esp)/i, name: "Aimbot + ESP", reply: "Built an aimbot and ESP menu with a page for each.",
    bricks: [
      { id: "title", kind: "label", label: "Aimbot + ESP" },
      { id: "pages", kind: "tabs", label: "", options: ["Aimbot", "ESP"], default: "Aimbot" },
      { id: "aim-on", kind: "checkbox", label: "Enable aimbot", default: false, bind: "aim_enabled", ...on("Aimbot") },
      { id: "aim-key", kind: "keybind", label: "Aim key", key: "MOUSE4", mode: "hold", bind: "aim_key", ...on("Aimbot") },
      { id: "smoothing", kind: "slider", label: "Smoothing", min: 1, max: 10, step: 0.5, default: 5, bind: "smoothing", enabled_when: { control: "aim-on" }, ...on("Aimbot") },
      { id: "esp-on", kind: "checkbox", label: "Enable ESP", default: true, bind: "esp_enabled", ...on("ESP") },
      { id: "box-color", kind: "color_picker", label: "Box colour", default: "#FF4040", bind: "box_color", enabled_when: { control: "esp-on" }, ...on("ESP") },
    ],
  },
  {
    asked: /\b(hud|sliders)\b/i, name: "Game HUD", reply: "Built a compact HUD with sliders for speed, jump height, and field of view.",
    bricks: [
      { id: "title", kind: "label", label: "Game HUD" },
      { id: "players", kind: "status", label: "Players", default: "none", bind: "players" },
      { id: "speed", kind: "slider", label: "Speed", min: 1, max: 10, step: 0.5, default: 1, bind: "speed" },
      { id: "jump", kind: "slider", label: "Jump height", min: 1, max: 5, step: 0.5, default: 1, bind: "jump_height" },
      { id: "fov", kind: "int_slider", label: "Field of view", min: 60, max: 120, step: 1, default: 90, bind: "fov" },
    ],
  },
  {
    asked: /\b(minimal|toggles?)\b/i, name: "Toggle panel", reply: "Built a minimal panel with three toggles.",
    bricks: [
      { id: "health", kind: "checkbox", label: "Infinite health", default: false, bind: "infinite_health" },
      { id: "ammo", kind: "checkbox", label: "Infinite ammo", default: false, bind: "infinite_ammo" },
      { id: "recoil", kind: "checkbox", label: "No recoil", default: false, bind: "no_recoil" },
      { id: "close", kind: "button", label: "Close", align: "center", action: "close", bind: "close_menu" },
    ],
  },
];

/** The brick a request such as "add a slider" is about. */
const ADDED: [RegExp, MenuWidgetKind][] = [
  [/\bslider/i, "slider"], [/\bbutton/i, "button"], [/\b(key|hotkey|keybind)/i, "keybind"],
  [/\bcolou?r/i, "color_picker"], [/\bstatus/i, "status"], [/\b(checkbox|toggle|option)/i, "checkbox"],
];

/** Draws a design in rows on a panel. The bricks of each page start in the same row. */
function draw({ name, bricks }: Design): MenuTemplate {
  const template = blankTemplate(slugify(name), name);
  let shared = 28;
  const rows: Record<string, number> = {};
  template.widgets = [
    { id: "panel", kind: "panel", label: "", x: 12, y: 12, w: 436, h: 536, z: 0 },
    ...bricks.map((brick) => {
      const page = brick.page?.name;
      const y = page ? rows[page] ?? shared : shared;
      if (page) rows[page] = y + 44;
      else shared = y + 44;
      return { ...brick, x: 32, y, w: 396, h: 32, z: 3 };
    }),
  ];
  return template;
}

/** Adds a brick below all others, on a canvas made taller when it has to be. */
function add(template: MenuTemplate, kind: MenuWidgetKind) {
  const y = Math.max(8, ...template.widgets.map((w) => w.y + w.h)) + 12;
  template.canvas.height = Math.max(template.canvas.height, y + 52);
  const taken = new Set(template.widgets.flatMap((w) => w.bind ?? []));
  const widget = addWidget(template, kind, { x: 32, y, w: Math.min(220, template.canvas.width - 32), h: 32 });
  widget.bind = uniqueBind(`ai_${kind}`, taken);
  return widget;
}

/** Like the real helper, it always returns a whole template, and edits the one it is given. */
function answer({ messages, template }: MenuAiRequest): { reply: string; template: MenuTemplate } {
  const asked = messages.filter((m) => m.role === "user").at(-1)?.content ?? "";
  const kind = /\badd\b/i.test(asked) && ADDED.find(([words]) => words.test(asked))?.[1];
  if (kind && template) {
    const { label } = add(template, kind);
    return { reply: `Added "${label}" below the other bricks.`, template };
  }
  const design = DESIGNS.find((d) => d.asked.test(asked));
  if (design || !template) return { reply: (design ?? DESIGNS[1]).reply, template: draw(design ?? DESIGNS[1]) };
  return { reply: "The preview helper left this menu as it is. Try a starter, or ask it to add a slider.", template };
}

/** The failure of the backend's `MenuTemplate::validate`, or null for a usable template. */
function invalid(template: MenuTemplate): string | null {
  return errorsIn(validateTemplate(template)).map((d) => d.message).join("; ") || null;
}

/** The menu commands by name. Like Tauri, they copy what goes in and out and fail with text. */
export function mockMenus(seed: MenuTemplate[], model: string): Record<string, (args: Args) => unknown> {
  let menus = clone(seed);

  function find(id: string): MenuTemplate {
    const found = menus.find((m) => m.id === id);
    if (!found) throw `menu template \`${id}\` was not found (fix: open Menus in the app and pick or recreate \`${id}\`)`;
    return found;
  }

  function save(template: MenuTemplate): MenuTemplate {
    const problem = invalid(template);
    if (problem) throw `MenuTemplateInvalid: ${problem} (fix: fix the highlighted field in the menu builder and save again)`;
    const saved = clone(template);
    saved.name = saved.name.trim();
    for (const widget of saved.widgets) {
      if (widget.kind !== "keybind") continue;
      widget.key = canonicalKey(widget.key!)!;
      delete widget.default;
    }
    menus = [...menus.filter((m) => m.id !== saved.id), saved]
      .sort((a, b) => Number(b.id === "default") - Number(a.id === "default") || a.name.localeCompare(b.name));
    return clone(saved);
  }

  return {
    menu_templates: () => ({ templates: clone(menus), broken: [] }),
    menu_template_save: ({ template }) => save(template),
    menu_template_check: ({ id }) => ({ diagnostics: validateTemplate(find(id)) }),
    menu_template_duplicate: ({ id, name }) => {
      const source = find(id);
      const title = name?.trim() || `${source.name} copy`;
      return save({ ...source, id: uniqueTemplateId(title, menus.map((m) => m.id)), name: title });
    },
    menu_template_delete: ({ id }) => {
      find(id);
      if (id === "default") throw "MenuTemplateBuiltIn: the built-in default menu template cannot be deleted (fix: duplicate it and edit the copy instead)";
      menus = menus.filter((m) => m.id !== id);
      return null;
    },
    menu_ai_chat: ({ request }): MenuAiResult => {
      const { reply, template } = answer(clone(request));
      const problem = invalid(template);
      if (problem) throw `The AI helper could not produce a valid menu template: ${problem}. Try asking again, or add the bricks by hand.`;
      return { reply, template, model: request.model?.trim() || model };
    },
  };
}
