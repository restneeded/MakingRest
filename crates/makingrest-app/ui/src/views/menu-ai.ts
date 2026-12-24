import { api, MenuAiMessage, MenuTemplate, Settings } from "../api";
import { clear, errorText, h, toast } from "../dom";
import { describe } from "../models";
import type { App } from "../main";
import type { EditTag } from "../menu-model";

// The AI helper pane in the menu builder. It uses the default model from Settings and
// keeps its conversation in memory for the current builder view.

export interface MenuAiPaneOptions {
  app: App;
  /** The template currently open on the canvas, sent as context with every message. */
  currentTemplate: () => MenuTemplate | null;
  /** Marks which template is open and how far its editing has come. */
  tag: () => EditTag | null;
  /** Whether that template is still open and has not been edited since. */
  isCurrent: (tag: EditTag | null) => boolean;
  /** Applies a valid template returned by the model as one undoable builder change. False
   *  when there is no open template to apply it to. */
  applyTemplate: (template: MenuTemplate) => boolean;
}

export interface MenuAiPane {
  el: HTMLElement;
  /** Refreshes model availability and redraws the pane, such as when its tab opens. */
  refresh(): void;
}

const STARTERS = [
  "Aimbot + ESP menu",
  "Sleek game HUD with sliders",
  "Item ESP with filters",
  "Minimal toggle panel",
];

export function menuAiPane(opts: MenuAiPaneOptions): MenuAiPane {
  let settings: Settings | null = null;
  let settingsLoading = false;
  let settingsError = "";
  let activeModel = "";
  let messages: MenuAiMessage[] = [];
  let draft = "";
  let busy = false;
  let lastError: string | null = null;
  let shouldFocus = false;
  /** A reply that came back to a menu other than the one it was made from. */
  let waiting: { template: MenuTemplate; madeFor: { id: string; name: string } } | null = null;

  const root = h("div.mb-ai");

  /** Reads the default model. Read again, it leaves the pane and what is typed in it alone
   *  unless the model is another one now. */
  async function loadSettings() {
    if (settingsLoading) return;
    const before = settings && !settingsError ? modelSpec() : null;
    settingsLoading = true;
    settingsError = "";
    if (before === null) render();
    try {
      settings = await api.settings();
      const model = settings.default_model?.trim() || "";
      activeModel = model;
    } catch (e) {
      settingsError = errorText(e);
    }
    settingsLoading = false;
    if (settingsError || modelSpec() !== before) render();
  }

  function modelSpec(): string {
    return activeModel || settings?.default_model?.trim() || "";
  }

  function hasModel(): boolean {
    return !!modelSpec();
  }

  /** Whether the default model is not known yet. */
  function checking(): boolean {
    return settingsLoading && !settings;
  }

  function openSettings() {
    sessionStorage.setItem("settings-tab", "model");
    opts.app.go({ view: "settings" });
  }

  function scrollMessages() {
    const box = root.querySelector<HTMLElement>(".mb-ai-messages");
    if (box) box.scrollTop = box.scrollHeight;
  }

  async function runChat() {
    const asked = opts.currentTemplate();
    if (busy || !hasModel() || !asked) return;
    const tag = opts.tag();
    const madeFor = { id: asked.id, name: asked.name };
    busy = true;
    lastError = null;
    waiting = null;
    render();
    try {
      const result = await api.menuAiChat({
        messages: messages.map((m) => ({ role: m.role, content: m.content })),
        template: asked,
        model: null,
      });
      if (result.model) activeModel = result.model;
      messages.push({ role: "assistant", content: result.reply || "Updated the menu." });
      if (result.template) {
        if (opts.isCurrent(tag)) {
          apply(result.template);
        } else {
          waiting = { template: result.template, madeFor };
          if (opts.currentTemplate()) toast("The menu changed while the AI helper was working, so its reply was not applied.", true);
        }
      }
    } catch (e) {
      lastError = errorText(e);
    } finally {
      busy = false;
      // Someone typing elsewhere in the builder by now keeps the focus.
      const active = document.activeElement;
      shouldFocus = !active || active === document.body || root.contains(active);
      render();
    }
  }

  function apply(template: MenuTemplate) {
    if (opts.applyTemplate(template)) toast("Applied the AI menu");
  }

  async function send(text = draft) {
    const content = text.trim();
    if (!content || busy || !hasModel()) return;
    if (!opts.currentTemplate()) {
      toast("Open or create a menu template first.", true);
      return;
    }
    messages.push({ role: "user", content });
    draft = "";
    await runChat();
  }

  function retry() {
    if (busy || !messages.length) return;
    void runChat();
  }

  function renderModel() {
    const spec = modelSpec();
    if (checking()) {
      return h("div.mb-ai-model", h("span.hint", "Checking your default model\u2026"));
    }
    if (settingsError) {
      return h("div.mb-ai-model",
        h("span.hint.err", `Could not read Settings: ${settingsError}`),
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => void loadSettings() }, "Try again"));
    }
    if (!spec) {
      return h("div.mb-ai-model", h("span.label", "Model"), h("span.hint", "No default model set"));
    }
    const choice = describe(spec, settings?.providers || []);
    return h("div.mb-ai-model",
      h("div.mb-ai-model-text",
        h("span.label", "Using"),
        h("span.mb-ai-model-name", choice.name),
        h("span.hint.mono.mb-ai-model-spec", spec)));
  }

  function renderNoModel() {
    return h("div.mb-ai-empty",
      h("div.mb-ai-empty-title", "No default model yet"),
      h("p.hint", "The menu helper uses your Default model and key from Settings. Pick a model there, then come back and describe the menu you want."),
      h("button.btn.btn-dark.btn-small", { type: "button", onclick: openSettings }, "Open Settings"));
  }

  function renderMessages() {
    const items: HTMLElement[] = [];
    if (!messages.length && !lastError && !busy) {
      items.push(h("div.mb-ai-greeting",
        h("p.hint", "Describe the menu you want and the helper will build a template you can adjust on the canvas."),
        h("div.mb-ai-starters", STARTERS.map((starter) =>
          h("button.mb-ai-starter", {
            type: "button",
            onclick: () => void send(starter),
          }, starter)))));
    }
    for (const message of messages) {
      items.push(h(`div.mb-ai-bubble.${message.role}`, message.content));
    }
    if (busy) {
      items.push(h("div.mb-ai-bubble.assistant.thinking", h("span.ready-dot"), h("span", "Thinking\u2026")));
    }
    if (lastError) {
      items.push(h("div.mb-ai-bubble.error",
        h("span.mb-ai-error-text", lastError),
        h("button.btn.btn-line.btn-small", { type: "button", disabled: busy, onclick: retry }, "Try again")));
    }
    return h("div.mb-ai-messages", items, renderWaiting());
  }

  /** Asks before a late reply replaces a menu it was not made from. */
  function renderWaiting() {
    const target = opts.currentTemplate();
    if (!waiting || !target) return null;
    const { template, madeFor } = waiting;
    const name = target.name || "this menu";
    return h("div.mb-ai-bubble.waiting",
      h("span", target.id === madeFor.id
        ? `This reply was not applied: "${name}" was edited after you asked. Applying it replaces the design with the reply, without those edits.`
        : `This reply was not applied: it was made for "${madeFor.name}", and "${name}" is open now. Applying it replaces the design of "${name}".`),
      h("div.mb-ai-waiting-actions",
        h("button.btn.btn-line.btn-small", {
          type: "button",
          onclick: () => {
            // Only the menu this card names may be replaced.
            if (opts.currentTemplate()?.id === target.id) {
              waiting = null;
              apply(template);
            }
            render();
          },
        }, `Replace "${name}"`),
        h("button.btn.btn-quiet.btn-small", { type: "button", onclick: () => { waiting = null; render(); } }, "Discard reply")));
  }

  function renderComposer() {
    const spec = modelSpec();
    const hasTemplate = !!opts.currentTemplate();
    const ready = !!spec && !checking() && !settingsError && hasTemplate;
    let sendBtn: HTMLButtonElement | null = null;
    const input = h("textarea.mb-ai-input", {
      rows: "2",
      placeholder: ready ? "Describe the menu, or ask for a change\u2026" : !hasTemplate ? "Open or create a menu first" : "Choose a default model first",
      "aria-label": "Message the AI menu helper",
      value: draft,
      disabled: busy || !ready,
    }) as HTMLTextAreaElement;
    const updateSendButton = () => {
      sendBtn?.toggleAttribute("disabled", busy || !ready || !draft.trim());
    };
    input.addEventListener("input", () => { draft = input.value; updateSendButton(); });
    input.addEventListener("keydown", (e: KeyboardEvent) => {
      if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
        e.preventDefault();
        void send();
      }
    });
    sendBtn = h("button.btn.btn-dark.btn-small.mb-ai-send", {
      type: "button",
      disabled: busy || !ready || !draft.trim(),
      onclick: () => void send(),
    }, busy ? "Thinking\u2026" : "Send") as HTMLButtonElement;
    return h("div.mb-ai-composer",
      input,
      h("div.mb-ai-composer-foot",
        h("span.hint", "Enter to send \u00b7 Shift+Enter for a new line"),
        sendBtn));
  }

  function render() {
    const spec = modelSpec();
    const ready = !!spec && !checking() && !settingsError;
    if (checking() || settingsError) {
      clear(root, renderModel());
    } else if (!ready) {
      clear(root, renderModel(), renderNoModel());
    } else {
      clear(root, renderModel(), renderMessages(), renderComposer());
    }
    scrollMessages();
    const input = shouldFocus ? root.querySelector<HTMLTextAreaElement>(".mb-ai-input") : null;
    if (input) {
      shouldFocus = false;
      input.focus({ preventScroll: true });
    }
  }

  function refresh() {
    // Before the first answer there is no box yet, so it gets the focus once there is.
    shouldFocus = true;
    render();
    // The default model may have been changed in Settings meanwhile.
    void loadSettings();
  }

  render();
  return { el: root, refresh };
}
