import { open } from "@tauri-apps/plugin-dialog";
import { api, RuntimeDriver, RuntimeDriverList, UserRuntimeDriver } from "../api";
import { clear, errorText, h, toast } from "../dom";

/** What each kind of access is called on screen. */
const TYPES: Record<string, string> = { process: "Standard access (default)", ironshield: "Ironshield (tvk.sys)", custom: "Uploaded driver" };

/** The id a new driver is saved under, or nothing when the name has no letter or number to use. */
function idFrom(name: string): string {
  return name.normalize("NFKD").replace(/[\u0300-\u036f]/g, "").toLowerCase()
    .replace(/[^a-z0-9]+/g, "-").replace(/^-/, "").slice(0, 64).replace(/-$/, "");
}

/** The backend's words for a failure, with the name this page uses. */
const problem = (e: unknown) => h("div.notice.err", errorText(e).replace(/runtime driver/gi, "driver"));

/** The drivers an External cheat can use: the built-in ones, and the user's own names for Ironshield. */
export function runtimeDriversTab(): HTMLElement {
  const formBox = h("div");
  const status = h("div");
  const listBox = h("div.rows");
  /** Every id in use, so a new name does not collide with a saved or built-in driver. */
  let taken = new Set<string>();
  /** The saved driver whose form is open. */
  let editing: string | null = null;

  function closeForm() {
    editing = null;
    clear(status);
    clear(formBox, h("button.btn.btn-dark", { type: "button", onclick: () => openForm() }, "Add driver"));
  }

  function openForm(existing?: RuntimeDriver) {
    editing = existing?.id ?? null;
    clear(status);
    const name = h("input", {
      type: "text", placeholder: "My driver", autocomplete: "off", "aria-label": "Driver name", value: existing?.name ?? "",
      onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter" && !e.isComposing) submit(); },
    }) as HTMLInputElement;
    let folder: string | undefined;
    const folderInput = h("input.mono", {
      type: "text", readonly: true, placeholder: existing?.adapter === "custom" ? "Keep the uploaded files" : "Choose the driver folder",
    }) as HTMLInputElement;
    const browse = h("button.btn.btn-line", { type: "button", onclick: async () => {
      const chosen = await open({ directory: true, multiple: false });
      if (typeof chosen === "string") { folder = chosen; folderInput.value = chosen; }
    } }, "Browse");
    const error = h("div", { role: "alert" });
    const save = h("button.btn.btn-dark", { type: "button", onclick: () => submit() }, "Save driver") as HTMLButtonElement;
    const cancel = h("button.btn.btn-quiet", { type: "button", onclick: closeForm }, "Cancel");
    const form = h("div.card.card-pad.stack",
      h("div.set-title", existing ? "Edit driver" : "New driver"),
      h("div.field", h("div.label", "Driver name"), name),
      h("div.field", h("div.label", "Driver folder"), h("div.inline", folderInput, browse)),
      error,
      h("div.inline", save, cancel));

    async function submit() {
      if (save.disabled) return;
      const title = name.value.trim();
      const id = existing?.id ?? idFrom(title);
      const wrong = !title ? "Enter a name for the driver."
        : !id ? "Use at least one English letter or number in the name."
        : !existing && taken.has(id) ? "This name is already used. Choose a different name."
        : !existing && !folder ? "Choose the folder containing the driver files."
        : null;
      if (wrong) { clear(error, h("div.notice.err", wrong)); return; }
      const driver: UserRuntimeDriver = { id, name: title, adapter: existing?.adapter ?? "custom", folder };
      save.disabled = true;
      clear(error);
      try {
        await api.runtimeDriverSave(driver, !!existing);
        toast(existing ? "Driver saved" : "Driver added");
        closeForm();
        await load();
      } catch (e) {
        clear(error, problem(e));
      } finally { save.disabled = false; }
    }

    clear(formBox, form);
    name.focus();
  }

  async function remove(id: string, name: string) {
    if (!window.confirm(`Remove ${name}?`)) return;
    clear(status);
    try {
      await api.runtimeDriverDelete(id);
      if (editing === id) closeForm();
      toast("Driver removed");
      await load();
    } catch (e) { clear(status, problem(e)); }
  }

  function row(title: string, hint: string, ...actions: HTMLElement[]) {
    return h("div.list-row.driver-row",
      h("div.set-text", h("div.set-title", title), h("div.hint", hint)), actions);
  }
  const removeButton = (id: string, name: string) =>
    h("button.btn.btn-quiet", { type: "button", onclick: () => remove(id, name) }, "Remove");

  async function load() {
    let list: RuntimeDriverList;
    try { list = await api.runtimeDrivers(); }
    catch (e) { clear(listBox, problem(e)); return; }
    taken = new Set([...list.drivers, ...list.broken].map((driver) => driver.id));
    const personal = list.drivers.filter((driver) => driver.source === "user");
    // A built-in driver's source can also be where it comes from.
    const builtin = list.drivers.filter((driver) => driver.source !== "user" && driver.id !== "process");
    clear(listBox,
      builtin.map((driver) => row(TYPES[driver.id] ?? driver.name, "Built in")),
      personal.map((driver) => row(driver.name, TYPES[driver.adapter] ?? driver.adapter,
        h("button.btn.btn-quiet", { type: "button", onclick: () => openForm(driver) }, "Edit"),
        removeButton(driver.id, driver.name))),
      list.broken.map((driver) => row(driver.id, "This driver cannot be read. Remove it, then add it again.",
        removeButton(driver.id, driver.id))));
  }

  closeForm();
  load();
  return h("section.section.stack.drivers",
    h("div.set-text",
      h("div.section-title", h("h2", "Drivers")),
      h("div.hint", "Add your own driver files, then pick the driver when you make an External cheat.")),
    formBox, status, listBox);
}
