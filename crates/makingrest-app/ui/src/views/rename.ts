// Naming a run where its name is shown: a pencil beside the name, and a box that takes the
// name's place while it is changed.
import { api, RunSummary } from "../api";
import { errorText, h, short, toast } from "../dom";
import { TITLE_MAX } from "../run-state.ts";

const PENCIL = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 13.5l.8-3.2 7.9-7.9 2.4 2.4-7.9 7.9z"/><path d="M9.6 4l2.4 2.4"/></svg>`;

export function renameButton(onclick: () => void): HTMLElement {
  return h("button.rename-btn", {
    type: "button", title: "Rename this run", "aria-label": "Rename this run", html: PENCIL,
    // It sits in a row that opens the run when clicked.
    onclick: (e: Event) => { e.stopPropagation(); onclick(); },
  });
}

/** The box for a run's new name. Enter saves it and Escape leaves the old one. `onClose`
 *  gets the name as it was kept, null when the run goes by its goal again, and undefined
 *  when nothing changed. The box stays open when the name could not be saved. */
export function renameBox(run: RunSummary, onClose: (title?: string | null) => void): HTMLElement {
  const before = run.title ?? "";
  let saving = false;
  const input = h("input", {
    type: "text", value: before, placeholder: short(run.goal || "Untitled run", 80),
    "aria-label": "Run name", title: "Leave it empty to show the goal",
    onkeydown: (e: KeyboardEvent) => {
      e.stopPropagation();
      // Enter and Escape belong to the input method while it composes a character.
      if (e.isComposing) return;
      if (e.key === "Enter") { e.preventDefault(); void save(); }
      else if (e.key === "Escape") { e.preventDefault(); cancel(); }
    },
  }) as HTMLInputElement;
  const buttons = [
    h("button.btn.btn-line.btn-small", { type: "button", onclick: () => void save() }, "Save"),
    h("button.btn.btn-quiet.btn-small", { type: "button", onclick: cancel }, "Cancel"),
  ] as HTMLButtonElement[];
  const lock = (on: boolean) => { saving = on; for (const el of [input, ...buttons]) el.disabled = on; };
  const start = () => { input.focus(); input.select(); };

  function cancel() { if (!saving) onClose(); }

  async function save() {
    if (saving) return;
    const name = input.value.trim();
    if (name === before) { onClose(); return; }
    lock(true);
    let kept: string | null;
    try {
      kept = await api.renameRun(run.id, name);
    } catch (e) {
      lock(false);
      input.focus();
      toast(errorText(e), true);
      return;
    }
    if ([...name].length > TITLE_MAX) toast(`Names are kept to ${TITLE_MAX} characters`);
    onClose(kept);
  }

  // Once the caller has put it in the page.
  queueMicrotask(start);
  return h("div.rename-box", { onclick: (e: Event) => e.stopPropagation() }, input, buttons);
}
