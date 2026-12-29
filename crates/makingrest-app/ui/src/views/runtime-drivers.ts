import { api, RuntimeDriverList, UserRuntimeDriver } from "../api";
import { clear, errorText, h, toast } from "../dom";

/** What each driver type is called on screen. */
const TYPES: Record<string, string> = { process: "Standard access (default)", ironshield: "Ironshield (tvk.sys)" };

/** Personal names for the fixed External runtime adapters. */
export function runtimeDriversTab(): HTMLElement {
  const page = h("div.stack");
  const listBox = h("div.rows");
  const status = h("div");
  let editing = false;

  const id = h("input.mono", { type: "text", placeholder: "my-driver", autocomplete: "off" }) as HTMLInputElement;
  const name = h("input", { type: "text", placeholder: "My driver", autocomplete: "off" }) as HTMLInputElement;
  const adapter = h("select",
    Object.entries(TYPES).map(([value, text]) => h("option", { value }, text))) as HTMLSelectElement;
  const save = h("button.btn", { type: "button", onclick: async () => {
    const driver: UserRuntimeDriver = { id: id.value.trim(), name: name.value.trim(), adapter: adapter.value };
    if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(driver.id)) {
      clear(status, h("div.notice.err", "For the driver id, use only lowercase letters, numbers, dashes, or underscores. Start with a letter or number."));
      return;
    }
    if (!driver.name) {
      clear(status, h("div.notice.err", "Enter a display name for the driver."));
      return;
    }
    try {
      await api.runtimeDriverSave(driver, editing);
      toast(editing ? "Driver saved" : "Driver added");
      reset();
      await load();
    } catch (e) { clear(status, h("div.notice.err", errorText(e))); }
  } }, "Add driver") as HTMLButtonElement;
  const cancel = h("button.btn.btn-quiet", { type: "button", onclick: () => { reset(); clear(status); } }, "Cancel") as HTMLButtonElement;
  cancel.hidden = true;

  function reset() {
    editing = false;
    id.value = "";
    id.disabled = false;
    name.value = "";
    adapter.value = "process";
    save.textContent = "Add driver";
    cancel.hidden = true;
  }
  function edit(driver: UserRuntimeDriver) {
    editing = true;
    id.value = driver.id;
    id.disabled = true;
    name.value = driver.name;
    adapter.value = driver.adapter;
    save.textContent = "Save driver";
    cancel.hidden = false;
    name.focus();
  }
  async function remove(driverId: string) {
    if (!window.confirm(`Remove driver ${driverId}?`)) return;
    try {
      await api.runtimeDriverDelete(driverId);
      if (editing && driverId === id.value) reset();
      toast("Driver removed");
      await load();
    } catch (e) { clear(status, h("div.notice.err", errorText(e))); }
  }
  async function load() {
    let list: RuntimeDriverList;
    try { list = await api.runtimeDrivers(); }
    catch (e) { clear(listBox, h("div.notice.err", errorText(e))); return; }
    const personal = list.drivers.filter((driver) => driver.source === "user");
    clear(listBox,
      personal.map((driver) => h("div.list-row",
        h("div.set-text", h("div.set-title", driver.name), h("div.hint", `${driver.id} · ${TYPES[driver.adapter] ?? driver.adapter}`)),
        h("button.btn.btn-quiet", { type: "button", onclick: () => edit(driver) }, "Edit"),
        h("button.btn.btn-quiet", { type: "button", onclick: () => remove(driver.id) }, "Remove"))),
      list.broken.map((driver) => h("div.list-row",
        h("div.set-text", h("div.set-title", `${driver.id} (cannot be read)`), h("div.hint", driver.error)),
        h("button.btn.btn-quiet", { type: "button", onclick: () => remove(driver.id) }, "Remove"))),
      !personal.length && !list.broken.length ? h("div.hint", "You have not added any drivers yet.") : null);
  }

  clear(page,
    h("section.section",
      h("div.section-title", h("h2", "External memory drivers")),
      h("div.hint", "Choose a name and the access type to use when building an External cheat."),
      listBox),
    h("section.section",
      h("div.section-title", h("h2", "Add a driver")),
      h("div.field", h("div.label", "Driver id"), id),
      h("div.field", h("div.label", "Display name"), name),
      h("div.field", h("div.label", "Driver type"), adapter),
      h("div.inline", save, cancel),
      status));
  load();
  return page;
}
