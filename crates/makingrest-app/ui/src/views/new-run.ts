import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { api, BrokenMenuTemplate, Defaults, GameSummary, MenuTemplate, Provider, StartRequest, WindowInfo } from "../api";
import { h, clear, toast, errorText } from "../dom";
import { CLAUDE, describe, keyProblem, providerOf } from "../models";
import { modelPicker } from "../model-picker";
import { monitorPicker } from "../monitor-picker";
import type { App } from "../main";

// The New run screen: a goal, a folder, and Start. Everything else comes from the
// defaults in Settings, and "Options" changes them for one run only. Those options
// apply only while the panel is open: a closed panel means the defaults, whatever it holds.

type Control = "default" | "on" | "off";

interface Draft {
  goal: string; workdir: string; gameDir: string;
  // Options, all optional.
  model: string; control: Control; picked: string[]; extraChecks: string[];
  // An executor for this run, empty for the default, and a switch for one model only.
  executor: string; oneModel: boolean;
  skipDefaultChecks: boolean; maxSteps: string; maxTime: string; goalFile: string; useFile: boolean;
  // Empty means the default monitor.
  monitor: string;
  // Workbench mode, overlay menu template, and game profile for this run. They live
  // under Cheat setup.
  mode: string; menuTemplate: string; gameId: string;
  // For a DMA run through the paired agent with a screen: the game program and folder on
  // the paired PC, as full paths there, or this PC's screen instead. Under Cheat setup.
  remoteTarget: string; remoteGameDir: string; localDesktop: boolean;
  // Visual goal images, as paths. Not remembered between visits.
  goalImages: string[];
  // Whether Options is open. Its options are used only when it is.
  moreOpen: boolean;
}

function loadBlank(): Draft {
  return {
    goalImages: [],
    goal: "", workdir: "", gameDir: "", model: "", control: "default", picked: [], monitor: "", executor: "", oneModel: false,
    mode: "external", menuTemplate: "default", gameId: "",
    remoteTarget: "", remoteGameDir: "", localDesktop: false,
    extraChecks: [], skipDefaultChecks: false, maxSteps: "", maxTime: "", goalFile: "", useFile: false, moreOpen: false,
  };
}

function loadDraft(): Draft {
  // The work folder is never remembered: it starts empty and means the Desktop.
  let saved: Partial<Draft> = {};
  try {
    const { workdir: _old, ...rest } = JSON.parse(localStorage.getItem("draft2") || "{}");
    saved = rest;
  } catch { /* Start with a clean draft after corrupted local storage. */ }
  const draft: Draft = { ...loadBlank(), ...saved };
  if (!["external", "internal", "dma"].includes(draft.mode)) draft.mode = "external";
  if (draft.menuTemplate == null) draft.menuTemplate = "default";
  if (typeof draft.gameId !== "string") draft.gameId = "";
  if (typeof draft.gameDir !== "string") draft.gameDir = "";
  if (typeof draft.remoteTarget !== "string") draft.remoteTarget = "";
  if (typeof draft.remoteGameDir !== "string") draft.remoteGameDir = "";
  draft.localDesktop = draft.localDesktop === true;
  return draft;
}

/** A full Windows path with a drive, as the paired PC needs it: `C:\Games` or `C:/Games`. */
export function isDrivePath(path: string): boolean {
  return /^[A-Za-z]:[\\/]/.test(path.trim());
}

export function newRunView(app: App): HTMLElement {
  const d = loadDraft();
  const save = () => localStorage.setItem("draft2", JSON.stringify({ ...d, picked: [], workdir: undefined, goalImages: undefined }));
  let providers: Provider[] = [];
  let defaults: Defaults | null = null;
  let starting = false;
  let menuTemplates: MenuTemplate[] = [];
  let brokenMenus: BrokenMenuTemplate[] = [];
  let games: GameSummary[] = [];

  const page = h("div.page");
  const errorBox = h("div");
  const summary = h("div.hint");
  let suggestions: string[] = [];
  const modelHint = h("div.hint");
  const modelPick = modelPicker({
    value: d.model,
    emptyLabel: () => `Use my default (${defaults?.model ? describe(defaults.model, providers).name : "none set"})`,
    providers: () => providers,
    suggestions: () => suggestions,
    extra: () => [defaults?.model, d.model],
    onChange: (spec) => { d.model = spec; save(); showModelHint(); },
  });
  function showModelHint() { modelHint.textContent = keyProblem((d.moreOpen && d.model) || defaults?.model || "", providers); }
  const executorHint = h("div.hint");
  const executorPick = modelPicker({
    value: d.executor,
    emptyLabel: () => defaults?.executor
      ? `Use my default executor (${describe(defaults.executor, providers).name})`
      : "None, one model does all the work",
    providers: () => providers,
    suggestions: () => suggestions,
    extra: () => [defaults?.executor, d.executor],
    onChange: (spec) => { d.executor = spec; save(); showExecutorHint(); },
  });
  function showExecutorHint() {
    const spec = d.moreOpen && d.oneModel ? "" : (d.moreOpen && d.executor) || defaults?.executor || "";
    executorHint.textContent = spec
      ? keyProblem(spec, providers) || "The model above plans and checks; this one does the hands-on work."
      : "";
  }

  function describeDefaults() {
    clear(summary, defaults?.model ? null : h("span.err", "Choose a model in Settings or Options."));
  }

  Promise.all([api.models(), api.settings(), api.defaults(), api.memoryGames().catch(() => [] as GameSummary[])]).then(([models, settings, def, loadedGames]) => {
    providers = settings.providers;
    defaults = def;
    suggestions = models;
    games = loadedGames;
    modelPick.update();
    executorPick.update();
    showModelHint();
    showExecutorHint();
    describeDefaults();
    renderModeHint();
    renderGameOptions();
    renderPaired();
    if ([d.model, d.executor, def.model, def.executor].some((spec) => spec && providerOf(spec) === CLAUDE)) {
      api.claudeStatus().then(() => { modelPick.update(); executorPick.update(); showModelHint(); showExecutorHint(); }).catch(() => {});
    }
  }).catch((e) => clear(summary, h("span.err", errorText(e))));

  // ----- start -----
  const startBtn = h("button.btn.btn-dark.btn-big", { onclick: start }, "Start");
  async function start() {
    if (starting) return;
    clear(errorBox);
    // A closed Options panel stands for no changes, so nothing hidden is applied.
    const o: Draft = d.moreOpen ? d : { ...loadBlank(), goal: d.goal, goalFile: d.goalFile, useFile: d.useFile, workdir: d.workdir, goalImages: d.goalImages };
    const def: Defaults = defaults || { model: null, executor: null, effort: null, executor_effort: null, allow_control: false, apps: [], windows: [], full_desktop: false, checks: [], visual_checks: [], max_steps: null, max_time: null, git_checkpoints: false, compact_at: null, when_stuck: "normal", monitor: "primary", no_research: false, no_git: false, github_writes: false, memory_enabled: true, memory_curate: "balanced", capture_self_admissions: true, capture_corrections: true, capture_wins: true, scan_project: true, memory_budget: "normal", workbench_mode: "external", dma_paired: true };
    const extra = o.extraChecks.map((c) => c.trim()).filter(Boolean);
    const picked = o.control === "off" ? [] : o.picked;
    // The paired PC's game goes only with the run that shows its fields, and never hidden.
    const paired = pairedScreen();
    const onPaired = paired && !d.localDesktop;
    const remoteTarget = onPaired ? d.remoteTarget.trim() : "";
    const remoteGameDir = onPaired ? d.remoteGameDir.trim() : "";
    const request: StartRequest = {
      goal: d.useFile ? undefined : d.goal,
      goal_file: d.useFile ? d.goalFile : undefined,
      model: o.model || undefined,
      workdir: d.workdir,
      game_dir: d.gameDir,
      // Anything given here replaces the matching defaults in the CLI, so extras are sent
      // together with the defaults they add to.
      verify: extra.length ? [...(o.skipDefaultChecks ? [] : def.checks), ...extra] : [],
      visual: extra.length && !o.skipDefaultChecks ? def.visual_checks : [],
      windows: picked.length ? def.windows : [],
      processes: picked.length ? [...new Set([...def.apps, ...picked])] : [],
      full_screen: picked.length ? def.full_desktop : false,
      allow_control: o.control === "on",
      no_allow_control: o.control === "off",
      no_default_checks: o.skipDefaultChecks,
      max_steps: parseInt(o.maxSteps) || undefined,
      max_time: o.maxTime.trim() || undefined,
      git_checkpoints: false,
      monitor: o.monitor || undefined,
      goal_images: d.goalImages,
      executor: o.oneModel ? undefined : o.executor || undefined,
      no_executor: o.oneModel,
      mode: d.mode || "external",
      menu_template: d.menuTemplate || undefined,
      game_id: d.gameId ? d.gameId : undefined,
      remote_target: remoteTarget || undefined,
      remote_game_dir: remoteGameDir || undefined,
      local_desktop: paired && d.localDesktop ? true : undefined,
    };
    const problem = (remoteTarget && !isDrivePath(remoteTarget)
        ? "Game executable on paired PC needs a full path on that PC, such as C:\\Games\\Demo\\demo.exe." : "")
      || (remoteGameDir && !isDrivePath(remoteGameDir)
        ? "Game folder on paired PC needs a full path on that PC, such as C:\\Games\\Demo." : "")
      || keyProblem(o.model || defaults?.model || "", providers)
      || (o.oneModel ? "" : keyProblem(o.executor || defaults?.executor || "", providers));
    if (problem) { clear(errorBox, h("div.notice.err", problem)); return; }
    starting = true;
    startBtn.setAttribute("disabled", "");
    startBtn.textContent = "Starting\u2026";
    try {
      const id = await api.start(request);
      toast(`Run ${id} started`);
      app.refreshSide();
      app.go({ view: "run", id });
    } catch (e) {
      clear(errorBox, h("div.notice.err", errorText(e)));
    } finally {
      starting = false;
      startBtn.removeAttribute("disabled");
      startBtn.textContent = "Start";
    }
  }

  // ----- visual goal images -----
  const IMAGE_EXT = ["png", "jpg", "jpeg", "gif", "webp"];
  const isImage = (path: string) => IMAGE_EXT.includes((path.split(".").pop() || "").toLowerCase());
  const goalThumbs = h("div.goal-thumbs");
  const goalDrop = h("div.goal-drop");
  const previews = new Map<string, Promise<string>>();
  function addImages(paths: string[]) {
    const images = paths.filter(isImage);
    if (paths.length && !images.length) { toast("Visual goal images must be png, jpg, gif, or webp", true); return; }
    for (const path of images) if (!d.goalImages.includes(path)) d.goalImages.push(path);
    renderGoalImages();
  }
  function renderGoalImages() {
    clear(goalThumbs, d.goalImages.map((path) => {
      const img = h("img", { alt: "" }) as HTMLImageElement;
      if (!previews.has(path)) previews.set(path, api.imagePreview(path));
      previews.get(path)!.then((src) => img.setAttribute("src", src)).catch(() => {});
      const name = path.split(/[\\/]/).pop() || path;
      return h("div.goal-thumb", { title: path }, img,
        h("button.x", { type: "button", title: "Remove", onclick: () => { d.goalImages = d.goalImages.filter((x) => x !== path); renderGoalImages(); } }, "\u00d7"),
        h("span.n", name));
    }));
  }
  clear(goalDrop,
    h("div.goal-drop-row",
      h("button.btn.btn-quiet", { type: "button", onclick: async () => {
        const picked = await open({ multiple: true, filters: [{ name: "Images", extensions: IMAGE_EXT }] });
        if (Array.isArray(picked)) addImages(picked);
        else if (typeof picked === "string") addImages([picked]);
      } }, "+ Add images")),
    goalThumbs);
  renderGoalImages();
  getCurrentWebview().onDragDropEvent((event) => {
    const payload = event.payload;
    if (payload.type === "enter" || payload.type === "over") goalDrop.classList.add("over");
    else goalDrop.classList.remove("over");
    if (payload.type === "drop") addImages(payload.paths);
  }).then((unlisten) => app.onLeave(unlisten)).catch(() => {});
  // ----- options -----
  const appBox = h("div");
  async function pickApps() {
    clear(appBox, h("div.hint", "Reading open windows\u2026"));
    try {
      const wins: WindowInfo[] = (await api.windows()).windows.filter((w) => w.title && w.title !== "MakingRest");
      const apps = [...new Set(wins.map((w) => w.process_name))].sort();
      clear(appBox, h("div.win-list", apps.map((name) => {
        const box = h("input", { type: "checkbox", checked: d.picked.includes(name) }) as HTMLInputElement;
        const title = wins.find((w) => w.process_name === name)?.title || "";
        return h("label.win", { onchange: () => { d.picked = box.checked ? [...d.picked, name] : d.picked.filter((x) => x !== name); renderPaired(); } },
          box, h("span.t", name), h("span.p", title));
      })));
    } catch (e) {
      clear(appBox, h("div.notice.err", errorText(e)));
    }
  }

  const controlSeg = h("div.seg");
  const controlNote = h("div.hint");
  function renderControl() {
    const opt = (value: Control, text: string) =>
      h(`button${d.control === value ? ".on" : ""}`, { onclick: () => { d.control = value; save(); renderControl(); renderPaired(); } }, text);
    clear(controlSeg, opt("default", "Use my default"), opt("on", "Allow"), opt("off", "Do not allow"));
    clear(controlNote, d.control === "off"
      ? "It can still see the screen but will not click or type."
      : "Clicks and typing stay inside the apps you approve. Press Ctrl+Alt+Backspace to stop at any time.",
      d.control !== "off" ? h("div", { style: "margin-top:calc(10px * var(--space))" }, h("button.btn.btn-line", { onclick: pickApps }, "Approve more apps for this run"), appBox) : null);
  }
  renderControl();

  const checksBox = h("div.rows");
  function renderChecks() {
    clear(checksBox,
      d.extraChecks.map((value, i) => h("div.list-row",
        h("input.mono", { type: "text", value, placeholder: "npm test", oninput: (e: Event) => { d.extraChecks[i] = (e.target as HTMLInputElement).value; save(); } }),
        h("button.btn.btn-quiet", { onclick: () => { d.extraChecks.splice(i, 1); save(); renderChecks(); } }, "Remove"))),
      h("div", h("button.btn.btn-quiet", { onclick: () => { d.extraChecks.push(""); renderChecks(); } }, "+ Add a check")));
  }
  renderChecks();

  const sw = (text: string, get: () => boolean, set: (v: boolean) => void) =>
    h("label.switch", h("input", { type: "checkbox", checked: get(), onchange: (e: Event) => { set((e.target as HTMLInputElement).checked); save(); } }), h("span", text));

  const goalBox = h("div");
  function renderGoal() {
    clear(goalBox, d.useFile
      ? h("div.inline",
          h("input.mono", { type: "text", value: d.goalFile, placeholder: "C:\\path\\to\\goal.json", oninput: (e: Event) => { d.goalFile = (e.target as HTMLInputElement).value; save(); } }),
          h("button.btn.btn-line", { onclick: async () => {
            const f = await open({ multiple: false, filters: [{ name: "Goal file", extensions: ["json"] }] });
            if (typeof f === "string") { d.goalFile = f; save(); renderGoal(); }
          } }, "Browse"))
      : h("textarea.goal.goal-big", {
          placeholder: "What should MakingRest do?",
          value: d.goal,
          oninput: (e: Event) => { d.goal = (e.target as HTMLTextAreaElement).value; save(); },
          onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) start(); },
        }));
  }
  renderGoal();

  const workdirInput = h("input.mono", { type: "text", value: d.workdir, placeholder: "Desktop (default)", oninput: (e: Event) => { d.workdir = (e.target as HTMLInputElement).value; save(); describeDefaults(); } }) as HTMLInputElement;
  const gameDirInput = h("input.mono", { type: "text", value: d.gameDir, placeholder: "Game install folder (optional)", oninput: (e: Event) => { d.gameDir = (e.target as HTMLInputElement).value; save(); } }) as HTMLInputElement;

  const modeSelect = h("select", { onchange: (e: Event) => { d.mode = (e.target as HTMLSelectElement).value; save(); renderModeHint(); renderPaired(); } }) as HTMLSelectElement;
  for (const [value, text] of [["external", "External (separate EXE)"], ["internal", "Internal (DLL + loader)"], ["dma", "DMA (card + paired helper)"]]) {
    modeSelect.append(h("option", { value }, text));
  }
  modeSelect.value = d.mode;
  const modeHint = h("div.hint");
  /** The DMA helper is set up in Settings, System. */
  function openSystem() {
    sessionStorage.setItem("settings-tab", "system");
    app.go({ view: "settings" });
  }
  async function renderModeHint() {
    if (d.mode !== "dma") {
      clear(modeHint);
      return;
    }
    clear(modeHint, "Checking the DMA helper\u2026");
    try {
      const st = await api.agentStatus();
      if (d.mode !== "dma") return;
      if (st.paired && st.reachable) {
        clear(modeHint, `DMA helper ready at ${st.endpoint || "the game PC"} (device ${st.device_id || "?"}).`);
      } else {
        clear(modeHint, "DMA helper is not connected yet. ",
          h("button.link-btn", { type: "button", onclick: openSystem }, "Set it up in Settings"));
      }
    } catch {
      clear(modeHint, "Could not check the DMA helper. ",
        h("button.link-btn", { type: "button", onclick: openSystem }, "Open Settings"));
    }
  }
  renderModeHint();

  // ----- the paired PC's game -----
  // A DMA run through the paired agent sees and clicks the paired PC's screen, so a game
  // it starts there is named by its path on that PC.
  const remoteTargetInput = h("input.mono", {
    type: "text", value: d.remoteTarget, placeholder: "C:\\Games\\Demo\\demo.exe",
    oninput: (e: Event) => { d.remoteTarget = (e.target as HTMLInputElement).value; save(); },
  }) as HTMLInputElement;
  const remoteGameDirInput = h("input.mono", {
    type: "text", value: d.remoteGameDir, placeholder: "C:\\Games\\Demo",
    oninput: (e: Event) => { d.remoteGameDir = (e.target as HTMLInputElement).value; save(); },
  }) as HTMLInputElement;
  // A whole row of the Cheat setup grid. It has no display of its own, so `hidden` hides it.
  const pairedBox = h("div.paired-game", { style: "grid-column:1 / -1" });
  /** Whether this run is a DMA run through the paired agent that asks for a screen: its
   *  own approved apps, or the default apps, windows, or full desktop. */
  function pairedScreen(): boolean {
    if (d.mode !== "dma" || !defaults || defaults.dma_paired === false) return false;
    const picked = d.moreOpen && d.control !== "off" ? d.picked : [];
    return picked.length > 0 || defaults.apps.length > 0 || defaults.windows.length > 0 || defaults.full_desktop;
  }
  function renderPaired() {
    const shown = pairedScreen();
    pairedBox.hidden = !shown;
    clear(pairedBox, shown ? [
      d.localDesktop ? null : h("div", { style: "display:grid;grid-template-columns:1fr 1fr;gap:calc(12px * var(--space))" },
        h("div.field", h("div.label", "Game executable on paired PC"), remoteTargetInput),
        h("div.field", h("div.label", "Game folder on paired PC (optional)"), remoteGameDirInput)),
      h("div.hint", d.localDesktop
        ? "The run sees and clicks this PC's screen; the game still runs on the paired PC."
        : "Full paths on the second machine, not this one. They let open_app start the installed game there; leave them empty if it is already running."),
      sw("Use this PC's screen instead", () => d.localDesktop, (v) => { d.localDesktop = v; renderPaired(); }),
    ] : null);
  }
  renderPaired();

  const templateSelect = h("select", {
    onchange: (e: Event) => { d.menuTemplate = (e.target as HTMLSelectElement).value; save(); renderTemplateHint(); },
  }, h("option", { value: "" }, "Loading menu templates\u2026")) as HTMLSelectElement;
  const templateHint = h("div.hint");
  function renderTemplateHint() {
    const broken = brokenMenus.find((b) => b.id === d.menuTemplate);
    clear(templateHint, broken
      ? h("span.err", `This menu's file cannot be read: ${broken.error}`)
      : d.menuTemplate && !menuTemplates.some((t) => t.id === d.menuTemplate)
        ? "Select a saved template."
        : null);
  }
  function renderTemplateOptions() {
    // A chosen menu whose file broke stays chosen, so it is not swapped for another unseen,
    // and so does no menu at all.
    if (d.menuTemplate && menuTemplates.length && ![...menuTemplates, ...brokenMenus].some((t) => t.id === d.menuTemplate)) {
      d.menuTemplate = menuTemplates.some((t) => t.id === "default") ? "default" : "";
      save();
    }
    clear(templateSelect,
      h("option", { value: "" }, "No menu template"),
      menuTemplates.map((t) => h("option", { value: t.id }, t.id === "default" ? "Default menu" : t.name)));
    if (d.menuTemplate && !menuTemplates.some((t) => t.id === d.menuTemplate)) {
      templateSelect.append(h("option", { value: d.menuTemplate }, `${d.menuTemplate} (${brokenMenus.some((b) => b.id === d.menuTemplate) ? "cannot be read" : "not saved"})`));
    }
    templateSelect.value = d.menuTemplate;
    renderTemplateHint();
  }
  function loadMenuTemplates() {
    api.menuTemplates().then((list) => {
      menuTemplates = list.templates;
      brokenMenus = list.broken;
      renderTemplateOptions();
    }).catch((e) => {
      menuTemplates = [];
      clear(templateSelect,
        h("option", { value: "" }, "No menu template"),
        d.menuTemplate ? h("option", { value: d.menuTemplate }, d.menuTemplate) : null);
      templateSelect.value = d.menuTemplate;
      clear(templateHint, h("span.err", `Could not load menu templates: ${errorText(e)}`));
    });
  }

  const gameSelect = h("select", {
    onchange: (e: Event) => { d.gameId = (e.target as HTMLSelectElement).value; save(); renderGameHint(); },
  }) as HTMLSelectElement;
  const gameHint = h("div.hint");
  function renderGameHint() {
    clear(gameHint, d.gameId && d.gameId !== "none" && !games.some((g) => g.id === d.gameId)
      ? "Select an available game."
      : null);
  }
  function renderGameOptions() {
    const current = d.gameId || "";
    clear(gameSelect,
      h("option", { value: "" }, "Auto-detect from target"),
      games.map((g) => h("option", { value: g.id }, `${g.name}${g.exe_name ? ` (${g.exe_name})` : ""}`)),
      h("option", { value: "none" }, "No game profile"));
    if (current && current !== "none" && !games.some((g) => g.id === current)) {
      gameSelect.append(h("option", { value: current }, `${current} (not loaded)`));
    }
    gameSelect.value = current;
    renderGameHint();
  }
  renderGameHint();

  const cheatBox = h("details.more",
    h("summary", "Cheat setup"),
    h("div.cheat-box.more-body",
      h("div.field", h("div.label", "Mode"), modeSelect, modeHint),
      h("div.field", h("div.label", "Game"), gameSelect, gameHint),
      h("div.field",
        h("div.label", "Menu"),
        h("div.inline", templateSelect,
          h("button.btn.btn-line", { type: "button", onclick: () => app.go({ view: "menus" }) }, "Edit")),
        templateHint),
      pairedBox));

  const more = h("details.more", {
      open: d.moreOpen,
      ontoggle: (e: Event) => { d.moreOpen = (e.target as HTMLDetailsElement).open; save(); showModelHint(); showExecutorHint(); renderPaired(); },
    },
    h("summary", "Options"),
    h("div.stack.more-body", { style: "gap:calc(20px * var(--space))" },
      h("div.field", h("div.label", "Model"), modelPick.el, modelHint),
      h("div.field", h("div.label", "Executor"), executorPick.el, executorHint,
        sw("One model does all the work this time", () => d.oneModel, (v) => { d.oneModel = v; showExecutorHint(); })),
      h("div.field", h("div.label", "Mouse and keyboard"), controlSeg, controlNote),
      h("div.field", h("div.label", "Monitor"), monitorPicker(true, () => d.monitor, (v) => { d.monitor = v; save(); }).element),
      h("div.field", h("div.label", "Extra checks for this run"), checksBox,
        h("div.hint", "Commands that must succeed in the work folder before the run counts as done."),
        sw("Skip my default checks this time", () => d.skipDefaultChecks, (v) => (d.skipDefaultChecks = v))),
      h("div", { style: "display:grid;grid-template-columns:1fr 1fr;gap:calc(12px * var(--space))" },
        h("div.field", h("div.label", "Step limit"), h("input", { type: "number", min: "1", value: d.maxSteps, placeholder: "your default", oninput: (e: Event) => { d.maxSteps = (e.target as HTMLInputElement).value; save(); } })),
        h("div.field", h("div.label", "Time limit"), h("input", { type: "text", value: d.maxTime, placeholder: "for example 30m", oninput: (e: Event) => { d.maxTime = (e.target as HTMLInputElement).value; save(); } }))),
      sw("Read the goal from a goal file instead", () => d.useFile, (v) => { d.useFile = v; renderGoal(); }),
    ));

  clear(page,
    h("header.head", h("div", h("h1", "New run"))),
    h("div.simple",
      goalBox,
      goalDrop,
      cheatBox,
      h("div", { style: "display:grid;grid-template-columns:1fr 1fr;gap:calc(12px * var(--space))" },
        h("div.field", h("div.label", "Work folder"),
          h("div.inline", workdirInput,
            h("button.btn.btn-line", { onclick: async () => {
              const f = await open({ directory: true, multiple: false, defaultPath: d.workdir || app.overview.desktop_dir });
              if (typeof f === "string") { d.workdir = f; workdirInput.value = f; save(); describeDefaults(); }
            } }, "Browse"))),
        h("div.field", h("div.label", "Game folder (read only)"),
          h("div.inline", gameDirInput,
            h("button.btn.btn-line", { onclick: async () => {
              const f = await open({ directory: true, multiple: false, defaultPath: d.gameDir || d.workdir || app.overview.desktop_dir });
              if (typeof f === "string") { d.gameDir = f; gameDirInput.value = f; save(); }
            } }, "Browse")))),
      h("div.start-row", startBtn, summary),
      errorBox,
      more,
    ),
  );
  loadMenuTemplates();
  return page;
}
