import { api, Settings } from "../api";
import { clear, errorText, h } from "../dom";
import { LOCAL } from "../models";
import type { App, Route } from "../main";

// The first-run welcome tour. It is a single self-contained modal: what the harness does,
// which providers are left after removing the refusal-prone ones, the game-cheat workbench,
// and a few ways to get started. It can be replayed from Settings, Advanced.

export const ONBOARDING_KEY = "makingrest.onboarding";
const STEPS = 4;

interface ProviderEntry {
  name: string;
  label: string;
  note: string;
}

interface ProviderGroup {
  title: string;
  note: string;
  providers: ProviderEntry[];
}

const PROVIDER_GROUPS: ProviderGroup[] = [
  {
    title: "Hosted choices",
    note: "Open a key with one of these and start making cheats. They host open and uncensored models that answer game-cheat work.",
    providers: [
      { name: "openrouter", label: "OpenRouter", note: "One key for hundreds of hosted models, including many uncensored ones." },
      { name: "orcarouter", label: "OrcaRouter", note: "Hosted router with open and abliterated models." },
      { name: "silkcompute", label: "Silk Compute", note: "Open-weight uncensored models on a hosted API." },
      { name: "venice", label: "Venice", note: "Private hosted models without a vendor system prompt in front." },
      { name: "uncensuredai", label: "UncensuredAI", note: "Abliterated models, billed per token." },
    ],
  },
  {
    title: "Local servers",
    note: "Run a model on this computer. No hosted key is required.",
    providers: [
      { name: "ollama", label: "Ollama", note: "Run open models on this PC." },
      { name: "lmstudio", label: "LM Studio", note: "Local model server on this PC." },
      { name: "vllm", label: "vLLM", note: "Fast local server for open models." },
      { name: "llamacpp", label: "llama.cpp server", note: "Run a local GGUF model over the OpenAI API." },
    ],
  },
  {
    title: "Other providers",
    note: "More built-in presets, Azure deployments, and any OpenAI compatible endpoint.",
    providers: [
      { name: "xai", label: "xAI", note: "Grok models." },
      { name: "groq", label: "Groq", note: "Fast hosted inference." },
      { name: "together", label: "Together AI", note: "Hosted open models." },
      { name: "deepseek", label: "DeepSeek", note: "DeepSeek models." },
      { name: "mistral", label: "Mistral", note: "Mistral models." },
      { name: "azure", label: "Azure OpenAI", note: "Your Azure deployment and endpoint." },
      { name: "compat", label: "Compatible server", note: "Any OpenAI compatible server, named in config.toml." },
    ],
  },
];

let activeOverlay: HTMLElement | null = null;

export function openOnboarding(app: App) {
  if (activeOverlay) {
    activeOverlay.focus({ preventScroll: true });
    return;
  }

  let step = 0;
  let settings: Settings | null = null;
  let loading = true;
  let loadError = "";
  let closed = false;

  const card = h("div.onboard-card", {
    role: "dialog",
    "aria-modal": "true",
    "aria-labelledby": "onboard-title",
    tabindex: "-1",
  });
  const overlay = h("div.onboard-overlay", card);
  activeOverlay = overlay;

  function markSeen() {
    localStorage.setItem(ONBOARDING_KEY, "1");
  }

  function close() {
    if (closed) return;
    closed = true;
    markSeen();
    document.removeEventListener("keydown", onKey);
    overlay.remove();
    activeOverlay = null;
  }

  function go(route: Route, tab?: string, focusProvider?: string) {
    close();
    if (tab) sessionStorage.setItem("settings-tab", tab);
    if (focusProvider) sessionStorage.setItem("settings-focus-provider", focusProvider);
    app.go(route);
  }

  async function loadSettings() {
    loading = true;
    loadError = "";
    render();
    try {
      settings = await api.settings();
    } catch (e) {
      loadError = errorText(e);
    }
    loading = false;
    render();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      close();
    } else if (e.key === "ArrowLeft" && step > 0) {
      e.preventDefault();
      step -= 1;
      render();
    } else if (e.key === "ArrowRight" && step < STEPS - 1) {
      e.preventDefault();
      step += 1;
      render();
    }
  }

  function headFor(index: number): { title: HTMLElement; lede: string } {
    switch (index) {
      case 0:
        return {
          title: h("h2", { id: "onboard-title" }, "Welcome to ", h("em", "MakingRest")),
          lede: "An agent runtime and a game-cheat workbench, built to finish a goal and prove it.",
        };
      case 1:
        return {
          title: h("h2", { id: "onboard-title" }, "Pick your ", h("em", "provider")),
          lede: "MakingRest works with whichever model you choose. These are the built-in choices that will happily make a game cheat. Add a key for a hosted provider, or run a model on this computer.",
        };
      case 2:
        return {
          title: h("h2", { id: "onboard-title" }, "Your game-cheat ", h("em", "workbench")),
          lede: "The harness ships with the tools a cheat run needs, from reading memory to building an overlay and verifying the result.",
        };
      default:
        return {
          title: h("h2", { id: "onboard-title" }, "Ready to ", h("em", "go")),
          lede: "Everything can be changed later in Settings. Here are the quickest ways to start. You can replay this tour from Settings \u2192 Advanced.",
        };
    }
  }

  function feature(title: string, text: string): HTMLElement {
    return h("div.onboard-feature",
      h("div.onboard-feature-title", title),
      h("div.hint", text));
  }

  function introStep(): HTMLElement {
    return h("div.onboard-features",
      feature("Goal-driven runs", "Give it a goal in plain words. It works step by step with a shell, files, the desktop, and the game-cheat workbench."),
      feature("Checks before done", "A run only counts as done when every check passes, whatever the model claims. Checks can be commands, screenshots, or both."),
      feature("Event log and memory", "Every step is written to an event log on disk, and what worked is remembered for later runs."),
      feature("Desktop control", "On Windows, approve windows or apps and let it look, click, type, and verify what changed. Nothing outside the approved scope is touched."),
      feature("Game-cheat workbench", "External, internal, and DMA modes, bundled binary analysis tools, overlay menus, and a tiny helper for the game PC."));
  }

  function providerPill(info: Settings["providers"][number] | undefined): HTMLElement {
    if (loading) return h("span.pill.plain", "Checking");
    if (loadError || !settings) return h("span.pill.plain", "Unknown");
    if (!info) return h("span.pill.missing", "Not listed");
    if (info.key_set || info.key_source === "env" || info.key_source === "saved") return h("span.pill.ok", "Set");
    if (!info.api_key_env) return h("span.pill.plain", "No key needed");
    return h("span.pill.missing", "Not set");
  }

  function providerCard(entry: ProviderEntry): HTMLElement {
    const info = settings?.providers.find((p) => p.name === entry.name);
    const local = LOCAL.includes(entry.name);
    const keyVar = info?.api_key_env
      ? `${info.api_key_env}${local ? " (optional)" : ""}`
      : loading ? "checking\u2026" : loadError ? "settings unavailable" : "no built-in key variable";
    return h("div.onboard-provider", { "data-provider": entry.name },
      h("div.onboard-provider-head",
        h("span.onboard-provider-name", entry.label),
        providerPill(info)),
      h("div.hint", entry.note),
      h("div.onboard-provider-foot",
        h("span.mono", keyVar),
        h("button.btn.btn-line.btn-small", {
          type: "button",
          onclick: () => go({ view: "settings" }, "keys", entry.name),
        }, "Open Keys")));
  }

  function providerStep(): HTMLElement {
    const status = loading
      ? h("div.ready-checking", h("span.ready-dot"), h("span.hint", "Checking which keys are already set\u2026"))
      : loadError
        ? h("div.notice.err",
            h("div", `Could not read your key status: ${loadError}`),
            h("div", { style: "margin-top:calc(8px * var(--space))" },
              h("button.btn.btn-line.btn-small", { type: "button", onclick: () => void loadSettings() }, "Try again")))
        : h("div.hint", "Key status comes from Settings. Keys are kept in Windows Credential Manager or environment variables.");
    return h("div.onboard-groups",
      status,
      PROVIDER_GROUPS.map((group) =>
        h("section.onboard-group",
          h("div.onboard-group-head",
            h("div.onboard-group-title", group.title),
            h("span.hint", group.note)),
          h("div.onboard-provider-grid", group.providers.map(providerCard)))));
  }

  function workbenchStep(): HTMLElement {
    return h("div.onboard-features",
      feature("External, Internal, and DMA", "Build a separate cheat EXE, a DLL plus loader, or a DMA cheat that reads through a card or MemProcFS and can drive the game PC through the paired helper."),
      feature("Overlay menu builder", "Drag bricks onto a canvas, move and resize them, and save templates to pick when you start a cheat. The overlay is generated when the cheat builds."),
      feature("AI menu helper", "Inside Menus, open the AI helper tab and describe the menu you want. It builds a template you can adjust on the canvas, with Undo if you want to go back."),
      feature("Bundled helper and tools", "The installer includes the workbench helper, binary analysis tools, a Cheat Engine bridge, dump importers, and build, launch, and verify commands."),
      feature("Ready-to-use checks", "Settings \u2192 Game workbench checks every tool and service and shows a fix when something is missing."),
      feature("DMA helper pairing", "Copy the tiny helper to the game PC, run it there, and pair it with the six-digit code so DMA runs can reach the game machine."));
  }

  function readyStep(): HTMLElement {
    return h("div.onboard-ready-grid",
      h("div.onboard-ready-card",
        h("div.t", "Set up a key"),
        h("div.hint", "Add a provider key or pick a local model in Settings \u2192 Keys."),
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => go({ view: "settings" }, "keys") }, "Set up a key")),
      h("div.onboard-ready-card",
        h("div.t", "Design a menu"),
        h("div.hint", "Open the menu builder and drag a few bricks, or ask the AI helper to draft one."),
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => go({ view: "menus" }) }, "Open the menu builder")),
      h("div.onboard-ready-card",
        h("div.t", "Start a run"),
        h("div.hint", "Give a goal, choose a cheat mode and menu template, and let it work."),
        h("button.btn.btn-line.btn-small", { type: "button", onclick: () => go({ view: "new" }) }, "Start a run")));
  }

  function bodyFor(index: number): HTMLElement {
    switch (index) {
      case 0: return introStep();
      case 1: return providerStep();
      case 2: return workbenchStep();
      default: return readyStep();
    }
  }

  function render() {
    const head = headFor(step);
    const dots = h("div.onboard-dots",
      Array.from({ length: STEPS }, (_, i) =>
        h(`button.onboard-dot${i === step ? ".on" : ""}`, {
          type: "button",
          "aria-label": `Go to step ${i + 1}`,
          title: `Step ${i + 1} of ${STEPS}`,
          onclick: () => { step = i; render(); },
        })));
    const back = h("button.btn.btn-line.btn-small", {
      type: "button",
      disabled: step === 0,
      onclick: () => { if (step > 0) { step -= 1; render(); } },
    }, "Back");
    const next = step === STEPS - 1
      ? h("button.btn.btn-dark.btn-small", { type: "button", onclick: close }, "Finish")
      : h("button.btn.btn-dark.btn-small", {
          type: "button",
          onclick: () => { if (step < STEPS - 1) { step += 1; render(); } },
        }, "Next");
    clear(card,
      h("div.onboard-head",
        h("div",
          h("div.onboard-kicker",
            h("span.label", "Welcome tour"),
            h("span.onboard-step-count", `${step + 1} / ${STEPS}`)),
          head.title,
          h("p", head.lede)),
        h("button.btn.btn-quiet.btn-small.onboard-skip", { type: "button", onclick: close }, "Skip")),
      h("div.onboard-body", bodyFor(step)),
      h("div.onboard-foot",
        dots,
        h("div.onboard-nav", back, next)));
    card.focus({ preventScroll: true });
  }

  document.addEventListener("keydown", onKey);
  document.body.append(overlay);
  render();
  void loadSettings();
}
