import { api, Defaults, Provider, ReStatus, Settings } from "../api";
import { h, clear, toast, errorText, applyDisplay } from "../dom";
import { LOCAL } from "../models";
import { modelPicker } from "../model-picker";
import { monitorPicker } from "../monitor-picker";
import type { App } from "../main";

// Settings has three tabs. Defaults holds what every run starts with, in plain words.
// Keys holds the model keys. Advanced keeps the raw config file and the paths.

type Tab = "defaults" | "keys" | "advanced";

const COMPACT: { value: number | null; text: string }[] = [
  { value: 64000, text: "Early (64,000 tokens)" },
  { value: 128000, text: "Sooner (128,000 tokens)" },
  { value: null, text: "Standard (256,000 tokens)" },
  { value: 512000, text: "Later (512,000 tokens)" },
];

export function settingsView(app: App): HTMLElement {
  let tab: Tab = (sessionStorage.getItem("settings-tab") as Tab) || "defaults";
  const page = h("div.page");
  const tabs = h("div.tabs");
  const body = h("div");
  let settings: Settings | null = null;

  function renderTabs() {
    const b = (t: Tab, text: string) => h(`button${tab === t ? ".on" : ""}`, { onclick: () => { tab = t; sessionStorage.setItem("settings-tab", t); renderTabs(); show(); } }, text);
    clear(tabs, b("defaults", "Defaults"), b("keys", "Keys"), b("advanced", "Advanced"));
  }

  async function show() {
    try {
      settings = await api.settings();
      if (tab === "defaults") clear(body, await defaultsTab(settings));
      else if (tab === "keys") clear(body, keysTab(settings, (s) => { settings = s; show(); }));
      else clear(body, advancedTab(app, settings, show));
    } catch (e) {
      clear(body, h("div.notice.err", errorText(e)));
    }
  }

  clear(page,
    h("header.head", h("div", h("div.label", "Settings"), h("h1", "How it ", h("em", "works for you")),
      h("p.lede", "Pick the defaults every run starts with and add your model keys. The command line reads the same settings."))),
    tabs, body);
  renderTabs();
  show();
  return page;
}

function row(title: string, help: string, control: HTMLElement | HTMLElement[], extra?: HTMLElement | null): HTMLElement {
  return h("div.set-row",
    h("div.set-text", h("div.set-title", title), h("div.hint", help)),
    h("div.set-control", control, extra || null));
}

function sw(get: () => boolean, set: (v: boolean) => void, disabled = false): HTMLElement {
  return h("label.switch", h("input", { type: "checkbox", checked: get(), disabled, onchange: (e: Event) => set((e.target as HTMLInputElement).checked) }));
}

function listEditor(items: string[], placeholder: string, mono = true): HTMLElement {
  const box = h("div.rows");
  const render = () => clear(box,
    items.map((value, i) => h("div.list-row",
      h(`input${mono ? ".mono" : ""}`, { type: "text", value, placeholder, oninput: (e: Event) => { items[i] = (e.target as HTMLInputElement).value; } }),
      h("button.btn.btn-quiet", { onclick: () => { items.splice(i, 1); render(); } }, "Remove"))),
    h("div", h("button.btn.btn-quiet", { onclick: () => { items.push(""); render(); } }, "+ Add")));
  render();
  return box;
}

async function defaultsTab(s: Settings): Promise<HTMLElement> {
  const d: Defaults = await api.defaults();
  const suggestions = await api.models().catch(() => [] as string[]);
  const providers = s.providers;
  const status = h("div");

  const model = modelPicker({
    value: d.model || "",
    emptyLabel: () => "None, ask each time",
    providers: () => providers,
    suggestions: () => suggestions,
    onChange: (spec) => { d.model = spec || null; },
  }).el;
  const executor = modelPicker({
    value: d.executor || "",
    emptyLabel: () => "None, one model does all the work",
    providers: () => providers,
    suggestions: () => suggestions,
    onChange: (spec) => { d.executor = spec || null; },
  }).el;

  // How hard each model thinks. The model's own default writes nothing.
  const effortPicker = (get: () => string | null, set: (v: string | null) => void) => {
    const box = h("div.seg");
    const render = () => {
      const b = (v: string | null, text: string, tip: string) =>
        h(`button${get() === v ? ".on" : ""}`, { type: "button", title: tip, onclick: () => { set(v); render(); } }, text);
      clear(box,
        b(null, "Model default", "Send no effort; the model or provider entry decides"),
        b("low", "Low", "Fastest and cheapest, least thinking"),
        b("medium", "Medium", "Some thinking"),
        b("high", "High", "Thinks carefully"),
        b("xhigh", "Extra high", "Thinks longer still"),
        b("max", "Max", "As much thinking as the model allows"));
    };
    render();
    return box;
  };
  const effort = effortPicker(() => d.effort, (v) => { d.effort = v; });
  const executorEffort = effortPicker(() => d.executor_effort, (v) => { d.executor_effort = v; });

  // Apps it may control: typed names plus a picker of what is open now.
  const appsBox = h("div");
  const renderApps = () => clear(appsBox, listEditor(d.apps, "notepad.exe"),
    h("div", { style: "margin-top:calc(6px * var(--space))" }, h("button.btn.btn-quiet", { onclick: async () => {
      try {
        const wins = (await api.windows()).windows.filter((w) => w.title && w.title !== "MakingRest");
        const names = [...new Set(wins.map((w) => w.process_name))].filter((n) => !d.apps.includes(n)).sort();
        if (!names.length) { toast("No other apps are open"); return; }
        clear(pickBox, h("div.win-list", names.map((n) => h("label.win", { onclick: () => { d.apps.push(n); clear(pickBox); renderApps(); } },
          h("span.t", n), h("span.p", wins.find((w) => w.process_name === n)?.title || "")))));
      } catch (e) { toast(errorText(e), true); }
    } }, "Pick from open apps")));
  const pickBox = h("div");
  renderApps();

  let visualOn = d.visual_checks.length > 0;
  const visualBox = h("div");
  const renderVisual = () => clear(visualBox, visualOn ? listEditor(d.visual_checks, "the page shows a green Saved message", false) : null);
  renderVisual();

  const compact = h("select") as HTMLSelectElement;
  const known = COMPACT.some((c) => c.value === d.compact_at);
  clear(compact, COMPACT.map((c) => h("option", { value: c.value === null ? "" : String(c.value) }, c.text)),
    known ? null : h("option", { value: String(d.compact_at) }, `Custom (${(d.compact_at || 0).toLocaleString()} tokens)`));
  compact.value = d.compact_at === null ? "" : String(d.compact_at);
  compact.addEventListener("change", () => (d.compact_at = compact.value ? parseInt(compact.value) : null));

  const stuck = h("div.seg");
  const renderStuck = () => {
    const b = (v: Defaults["when_stuck"], text: string) => h(`button${d.when_stuck === v ? ".on" : ""}`, { onclick: () => { d.when_stuck = v; renderStuck(); } }, text);
    clear(stuck, b("early", "Change course early"), b("normal", "Balanced"), b("patient", "Keep trying longer"));
  };
  renderStuck();

  const curate = h("div.seg");
  const renderCurate = () => {
    const b = (v: Defaults["memory_curate"], text: string) => h(`button${d.memory_curate === v ? ".on" : ""}`, { onclick: () => { d.memory_curate = v; renderCurate(); } }, text);
    clear(curate, b("off", "Off"), b("rules", "Rules only"), b("balanced", "Balanced"), b("model", "Thorough"));
  };
  renderCurate();

  const budget = h("div.seg");
  const renderBudget = () => {
    const b = (v: Defaults["memory_budget"], text: string) => h(`button${d.memory_budget === v ? ".on" : ""}`, { onclick: () => { d.memory_budget = v; renderBudget(); } }, text);
    clear(budget, b("low", "Less"), b("normal", "Normal"), b("high", "More"), d.memory_budget === "custom" ? b("custom", "Your own numbers") : null);
  };
  renderBudget();

  const modeBox = h("div.seg");
  const renderMode = () => {
    const b = (v: string, text: string) => h(`button${(d.workbench_mode || "external") === v ? ".on" : ""}`, { type: "button", onclick: () => { d.workbench_mode = v; renderMode(); } }, text);
    clear(modeBox, b("external", "External"), b("internal", "Internal"), b("dma", "DMA"));
  };
  renderMode();

  const saveBtn = h("button.btn.btn-dark", { onclick: async () => {
    clear(status);
    const clean = (xs: string[]) => xs.map((x) => x.trim()).filter(Boolean);
    const out: Defaults = { ...d, apps: clean(d.apps), windows: clean(d.windows), checks: clean(d.checks), visual_checks: visualOn ? clean(d.visual_checks) : [] };
    try {
      await api.saveDefaults(out);
      toast("Saved your defaults");
    } catch (e) {
      clear(status, h("div.notice.err", errorText(e)));
    }
  } }, "Save defaults");

  // Kept in this window only and applied at once, so it needs no Save.
  const display = (key: string, choices: [string, string][]) => {
    const box = h("div.seg");
    const render = () => {
      const now = localStorage.getItem(key) || "1";
      clear(box, choices.map(([v, text]) => h(`button${now === v ? ".on" : ""}`, {
        onclick: () => { localStorage.setItem(key, v); applyDisplay(); render(); },
      }, text)));
    };
    render();
    return box;
  };

  return h("div.stack", { style: "gap:calc(34px * var(--space));max-width:940px" },
    h("section",
      h("div.section-title", h("span.num", "\u2014"), h("h2", "Display")),
      row("Text size", "The size of all text in the window. Takes effect at once.",
        display("text-size", [["0.9", "Small"], ["1", "Default"], ["1.1", "Large"], ["1.25", "Larger"]])),
      row("Spacing", "How much room there is around and between things. Takes effect at once.",
        display("spacing", [["0.8", "Compact"], ["1", "Default"], ["1.2", "Roomy"]]))),
    h("section",
      h("div.section-title", h("span.num", "I"), h("h2", "Model")),
      row("Default model", "The model a run uses unless you pick another one for that run. Models that still need a key say so.", model),
      row("Effort", "How hard the model above thinks on each step. With an executor set, this is the planner's effort. Higher effort is slower and costs more. Models without an effort setting ignore it, and OpenAI style providers stop at high.", effort),
      row("Executor", "A cheaper model to hand the hands-on work to. With one set, the model above plans: it looks around, writes a plan, and delegates each piece to this one, then checks the result.", executor),
      row("Executor effort", "How hard the executor thinks on each step. Used only when an executor is set.", executorEffort)),
    h("section",
      h("div.section-title", h("span.num", "II"), h("h2", "Your computer")),
      row("Let it use the mouse and keyboard", "Off means it can look at the screen but never clicks or types. On, it acts only inside the apps below. Ctrl+Alt+Backspace stops it at any time.",
        sw(() => d.allow_control, (v) => (d.allow_control = v))),
      row("Apps it may control", "Program names such as chrome.exe. Every window of these apps is approved, and nothing else is.", appsBox, pickBox),
      row("Allow the whole screen", "Approves every window. Only turn this on if you will watch the run.", sw(() => d.full_desktop, (v) => (d.full_desktop = v))),
      row("Monitor", "Which screen it looks at and controls. Screenshots show only that monitor, and clicks outside it are refused. Identify flashes each monitor's number on its screen.",
        monitorPicker(false, () => d.monitor || "primary", (v) => (d.monitor = v || "primary")).element)),
    h("section",
      h("div.section-title", h("span.num", "III"), h("h2", "Checking the work")),
      row("Checks to run every time", "Commands that must succeed in the work folder before a run counts as done, such as npm test. Leave empty to trust the model.", listEditor(d.checks, "cargo test")),
      row("Check the result by looking at the screen", "After the work is done, a screenshot is compared with what you describe here.",
        sw(() => visualOn, (v) => { visualOn = v; if (v && !d.visual_checks.length) d.visual_checks.push(""); renderVisual(); }), visualBox),
      row("Save a git checkpoint after each step", "Every step can be rolled back if it goes wrong. A folder that is not a git repository is made into one when the run starts.", sw(() => d.git_checkpoints, (v) => (d.git_checkpoints = v)))),
    h("section",
      h("div.section-title", h("span.num", "IV"), h("h2", "Research and code")),
      row("Let it search the web and read pages", "The model gets web_search and web_fetch, so it can look things up while it works. Search needs no key. A Tavily or Brave key under Keys gives better results.",
        sw(() => !d.no_research, (v) => (d.no_research = !v))),
      row("Let it use git and GitHub", "In a git repository the model gets git tools to see changes, read history, and commit, and a github tool to read issues, pull requests, and CI results. A GitHub token under Keys lets it see private repositories.",
        sw(() => !d.no_git, (v) => (d.no_git = !v))),
      row("Let it push and post on GitHub", "Pushes its own branches, never main, and comments, opens issues, and opens pull requests in your name. These are public, so leave this off unless you want runs to do it.",
        sw(() => d.github_writes, (v) => (d.github_writes = v)))),
    h("section",
      h("div.section-title", h("span.num", "V"), h("h2", "Memory")),
      row("Remember what worked", "It keeps notes on what worked and what did not, and checks them against new results. Off, runs neither read nor write memory.",
        sw(() => d.memory_enabled, (v) => (d.memory_enabled = v))),
      row("Tidying", "How much it tidies memory after a run: merging near duplicates, settling contradictions, and retiring notes that stopped helping. Thorough also asks the model once when the rules are unsure.", curate),
      row("Notice its own mistakes", "When the model says it got something wrong, that becomes a candidate note.",
        sw(() => d.capture_self_admissions, (v) => (d.capture_self_admissions = v))),
      row("Learn from your corrections", "When you correct a run or say it did well, that is noted.",
        sw(() => d.capture_corrections, (v) => (d.capture_corrections = v))),
      row("Keep what worked", "Fixes and approaches that still held at the end of a run become notes.",
        sw(() => d.capture_wins, (v) => (d.capture_wins = v))),
      row("Read the project's files into memory", "On a project's first run, and when its manifests change, the run reads them (Cargo.toml, package.json, and the like) and notes the languages, build and test commands, and layout. After Clean memory this is what the next run starts with. Off, a run starts with nothing it did not learn itself.",
        sw(() => d.scan_project !== false, (v) => (d.scan_project = v))),
      row("How much memory a run sees", "Scales every memory budget together. Less leaves more room for the work, more gives runs more past notes.", budget)),
    h("section",
      h("div.section-title", h("span.num", "VI"), h("h2", "Focus")),
      row("Summarize long conversations", "When a run's conversation gets this long, older parts are summarized so it stays on task.", compact),
      row("When it gets stuck", "How soon it stops repeating itself and tries a different approach.", stuck),
      row("Limits", "A run stops after this many steps or this much time. Empty means 50 steps and 30 minutes.",
        h("div", { style: "display:grid;grid-template-columns:1fr 1fr;gap:calc(10px * var(--space))" },
          h("input", { type: "number", min: "1", placeholder: "50 steps", value: d.max_steps ?? "", oninput: (e: Event) => { const v = parseInt((e.target as HTMLInputElement).value); d.max_steps = Number.isFinite(v) ? v : null; } }),
          h("input", { type: "text", placeholder: "30m", value: d.max_time ?? "", oninput: (e: Event) => { d.max_time = (e.target as HTMLInputElement).value.trim() || null; } })))),
    h("section",
      h("div.section-title", h("span.num", "VII"), h("h2", "Reverse engineering")),
      row("Reverse engineering mode", "Runs get tools to inspect programs, decompile them with REA, and diagnose crash dumps. Off, runs carry none of these tools. A single run can still turn it on with --re.",
        sw(() => d.re_mode, (v) => (d.re_mode = v))),
      row("REA", "The analysis backend for decompiling, with the Ghidra engine and the JDK it runs on. Install fetches the pinned versions once into MakingRest's tools folder in your local app data and checks each download. Crash dumps and the local views work without it.", reCard())),
    h("section",
      h("div.section-title", h("span.num", "VIII"), h("h2", "Game workbench")),
      row("Default cheat mode", "External builds a separate EXE, internal builds a DLL plus a loader the model writes, and DMA reads through a card with the paired agent or a capture-card plus Arduino-HID fallback. A single run can override this under More options.", modeBox)),
    h("div", { style: "display:flex;gap:calc(12px * var(--space));align-items:center" }, saveBtn, h("span.hint", `Saved to ${s.config_path}`)),
    status,
  );
}

// The REA status card. It loads on its own so the rest of the tab does not wait for it.
function reCard(): HTMLElement {
  const card = h("div.stack", { style: "gap:calc(8px * var(--space))" }, h("span.hint", "Checking\u2026"));
  let installing = false;

  const render = (st: ReStatus | null, error?: string) => {
    if (!st) {
      clear(card, h("div.notice.err", error || "Could not check REA."), h("div", button("Check again", false)));
      return;
    }
    const pill = st.ready ? h("span.pill.ok", "Ready") : h("span.pill.missing", "Not ready");
    const version = st.installed ? `REA ${st.installed} installed` : "REA not installed";
    const node = st.node ? `Node.js ${st.node_version || "?"}` : "Node.js not found";
    const engine = st.engine ? `Engine: ${st.engine}` : "No native engine found";
    const adds = st.components.filter((c) => c.needed);
    const mb = Math.ceil(adds.reduce((n, c) => n + c.download_bytes, 0) / 1e6);
    const complete = !!st.installed && !st.update_available && !adds.length;
    const label = complete ? "Reinstall REA"
      : !st.installed ? `Install${adds.length ? ` (${mb} MB more)` : ""}`
      : st.update_available ? `Update to ${st.pinned}`
      : `Install ${adds.map((c) => c.name).join(" and ")} (${mb} MB)`;
    const canInstall = st.node_ok || st.components.some((c) => c.id === "node" && c.needed);
    const have = st.components.filter((c) => c.installed).map((c) => `${c.name} ${c.installed}`);
    clear(card,
      h("div.inline", { style: "gap:calc(10px * var(--space));align-items:center" }, pill, h("span", `${version} \u00b7 ${node} \u00b7 ${engine}`)),
      st.problems.length ? h("div.stack", { style: "gap:calc(4px * var(--space))" }, st.problems.map((p) => h("div.hint.err", p))) : null,
      st.notes.length ? h("div.stack", { style: "gap:calc(4px * var(--space))" }, st.notes.map((n) => h("div.hint", n))) : null,
      have.length ? h("div.hint", `Also installed by MakingRest: ${have.join(", ")}`) : null,
      h("div.hint.mono", st.tools_dir),
      h("div.inline", { style: "gap:calc(8px * var(--space))" }, button(label, true, !canInstall, complete), button("Check again", false)));
  };

  function button(text: string, install: boolean, disabled = false, reinstall = false): HTMLElement {
    const b = h(`button.btn.${install ? "btn-dark" : "btn-line"}`, { disabled: disabled || installing, onclick: async () => {
      if (install) {
        installing = true;
        b.textContent = "Installing\u2026 this can take several minutes";
        b.setAttribute("disabled", "");
        try { render(await api.reInstall(reinstall)); toast("Reverse engineering tools are installed"); }
        catch (e) { render(null, errorText(e)); }
        finally { installing = false; }
      } else {
        clear(card, h("span.hint", "Checking\u2026"));
        api.reStatus().then((st) => render(st)).catch((e) => render(null, errorText(e)));
      }
    } }, text);
    return b;
  }

  api.reStatus().then((st) => render(st)).catch((e) => render(null, errorText(e)));
  return card;
}

function sourceText(p: Provider, store: string): { text: string; cls: string } {
  switch (p.key_source) {
    case "env": return { text: `Set by ${p.api_key_env}`, cls: "ok" };
    case "saved": return { text: `Saved in ${store}`, cls: "ok" };
    case "none": return { text: "No key needed", cls: "" };
    case "gh": return { text: "From your gh sign-in", cls: "ok" };
    default: return LOCAL.includes(p.name) ? { text: "Optional", cls: "" } : { text: "Not set", cls: "missing" };
  }
}

function keysTab(s: Settings, done: (s: Settings) => void): HTMLElement {
  const order = ["openrouter", "orcarouter", "silkcompute", "anthropic", "openai", "gemini", "venice", "uncensuredai"];
  const rank = (p: Provider) => { const i = order.indexOf(p.name); return i < 0 ? order.length + (LOCAL.includes(p.name) ? 1 : 0) : i; };
  const rows = s.providers.filter((p) => p.api_key_env).sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
  return h("div.stack", { style: "gap:calc(18px * var(--space));max-width:1040px" },
    h("p.mute", { style: "max-width:760px" }, s.can_save_keys
      ? `Keys are saved in ${s.key_store} on this computer, never in a file. The app only knows whether a key is set. If an environment variable is set it wins over a saved key. The command line uses the same keys.`
      : "This system has no key store yet, so set each provider's environment variable and restart the app."),
    h("div.card", rows.map((p) => keyRow(p, s, done))),
    h("div.section-title", { style: "margin-top:calc(14px * var(--space))" }, h("h2", "Search keys")),
    h("p.mute", { style: "max-width:760px" },
      "Optional. Web search works without any of these. With a key the model gets better results, and the best one you have is used first: Tavily, then Brave, then the free search."),
    h("div.card", s.search_keys.map((k) => keyRow({
      name: k.name, kind: "search", base_url: null, api_key_env: k.api_key_env, key_set: k.key_set,
      key_source: k.key_source, from_config: false, about: k.label,
    }, s, done, k.about))),
    h("div.section-title", { style: "margin-top:calc(14px * var(--space))" }, h("h2", "GitHub")),
    h("p.mute", { style: "max-width:760px" },
      "Optional. Runs get git and GitHub tools either way; a token lets them see private repositories. Saved the same way as the keys above."),
    h("div.card", keyRow({
      name: s.github_key.name, kind: "github", base_url: null, api_key_env: s.github_key.api_key_env, key_set: s.github_key.key_set,
      key_source: s.github_key.key_source, from_config: false, about: s.github_key.label,
    }, s, done, s.github_key.about)));
}

function keyRow(p: Provider, s: Settings, done: (s: Settings) => void, note?: string): HTMLElement {
  const src = sourceText(p, s.key_store);
  const input = h("input.mono", { type: "password", placeholder: p.key_source === "saved" ? "Saved. Paste a new key to replace it" : "Paste your key", autocomplete: "off", spellcheck: "false", disabled: !s.can_save_keys }) as HTMLInputElement;
  const result = h("div.hint");
  const busy = (b: HTMLElement, on: boolean, text: string) => { if (on) b.setAttribute("disabled", ""); else b.removeAttribute("disabled"); b.textContent = text; };
  const saveBtn = h("button.btn.btn-dark", { disabled: !s.can_save_keys, onclick: async () => {
    if (!input.value.trim()) { result.textContent = "Paste a key first."; return; }
    busy(saveBtn, true, "Saving\u2026");
    try {
      const next = await api.saveKey(p.name, input.value);
      input.value = "";
      toast(`Saved the ${p.about} key`);
      done(next);
    } catch (e) {
      input.value = "";
      clear(result, h("span.err", errorText(e)));
      busy(saveBtn, false, "Save");
    }
  } }, "Save");
  const removeBtn = h("button.btn.btn-line", { disabled: p.key_source !== "saved", onclick: async () => {
    try { const next = await api.removeKey(p.name); toast(`Removed the saved ${p.about} key`); done(next); }
    catch (e) { clear(result, h("span.err", errorText(e))); }
  } }, "Remove");
  const testBtn = h("button.btn.btn-line", { disabled: p.key_source === "missing" && !LOCAL.includes(p.name), onclick: async () => {
    busy(testBtn, true, "Testing\u2026");
    clear(result);
    try {
      const r = await api.testKey(p.name);
      clear(result, h(r.ok ? "span.good" : "span.err", r.message));
    } catch (e) {
      clear(result, h("span.err", errorText(e)));
    } finally { busy(testBtn, false, "Test"); }
  } }, "Test");
  input.addEventListener("keydown", (e) => { if ((e as KeyboardEvent).key === "Enter") saveBtn.click(); });
  return h("div.key-row",
    h("div.key-name", h("div.set-title", p.about), h("div.hint.mono", p.api_key_env), note ? h("div.hint", note) : null),
    h("div.key-state", h(`span.pill.${src.cls || "plain"}`, src.text)),
    h("div.key-edit", h("div.inline", input, saveBtn, removeBtn, testBtn), result));
}

function advancedTab(app: App, s: Settings, reload: () => void): HTMLElement {
  const editor = h("textarea.code", { spellcheck: "false", value: s.raw || "# MakingRest config\n" }) as HTMLTextAreaElement;
  const err = h("div", s.parse_error ? h("div.notice.err", s.parse_error) : null);
  return h("div.stack", { style: "gap:calc(40px * var(--space))" },
    h("section",
      h("div.section-title", h("span.num", "I"), h("h2", "Providers")),
      h("div.card", h("table.list",
        h("thead", h("tr", h("th", "Name"), h("th", "Kind"), h("th", "Base URL"), h("th", "Key"))),
        h("tbody", s.providers.map((p) => h("tr",
          h("td", h("span.mono", { style: "font-weight:600" }, p.name), h("span.sub", p.about)),
          h("td.mono", { style: "color:var(--ink-3)" }, p.kind),
          h("td.mono", { style: "color:var(--ink-3);overflow-wrap:anywhere" }, p.base_url || "needs a base URL"),
          h("td", p.api_key_env ? h("span", h("span.mono", p.api_key_env), h("span.sub", sourceText(p, s.key_store).text)) : h("span.mute", "no key needed")))))))),
    h("section",
      h("div.section-title", h("span.num", "II"), h("h2", "Where things live")),
      h("dl.kv", { style: "font-size:calc(14.5px * var(--text))" },
        h("dt", "Default model"), h("dd.mono", s.default_model || "not set"),
        h("dt", "Memory database"), h("dd.mono", s.memory_path),
        h("dt", "State folder"), h("dd.mono", s.state_dir),
        h("dt", "Config file"), h("dd.mono", s.config_path, h("span.sub", s.config_from_env ? "from MAKINGREST_CONFIG" : s.config_exists ? "exists" : "not created yet")),
        h("dt", "Saved keys"), h("dd", s.key_store),
        h("dt", "CLI"), h("dd.mono", app.overview.cli || "not found")),
      h("div", { style: "margin-top:calc(16px * var(--space))" },
        h("button.btn.btn-line", { onclick: () => api.openFolder(s.state_dir).catch((e) => toast(errorText(e), true)) }, "Open state folder"))),
    h("section",
      h("div.section-title", h("span.num", "III"), h("h2", "config.toml")),
      h("p.mute", { style: "margin-bottom:calc(14px * var(--space));max-width:720px" },
        "The file the app and the command line both read. It is checked before saving, and a key written into it is refused. Sections: default_model, [run], [providers.NAME], [models.\"provider:model\"], [compaction], [memory]."),
      editor, err,
      h("div", { style: "margin-top:calc(14px * var(--space));display:flex;gap:calc(10px * var(--space))" },
        h("button.btn.btn-dark", { onclick: async () => {
          try { await api.saveSettings(editor.value); toast("Saved config.toml"); reload(); }
          catch (e) { clear(err, h("div.notice.err", { style: "margin-top:calc(12px * var(--space))" }, errorText(e))); }
        } }, "Save"),
        h("button.btn.btn-line", { onclick: reload }, "Revert"))),
  );
}
