import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { api, Defaults, Provider, StartRequest, WindowInfo } from "../api";
import { h, clear, toast, errorText } from "../dom";
import { describe, keyProblem } from "../models";
import { modelPicker } from "../model-picker";
import { monitorPicker } from "../monitor-picker";
import type { App } from "../main";

// The New run screen: a goal, a folder, and Start. Everything else comes from the
// defaults in Settings, and "More options" changes them for one run only. Those options
// apply only while the panel is open: a closed panel means the defaults, whatever it holds.

type Control = "default" | "on" | "off";

interface Draft {
  goal: string; workdir: string;
  // More options, all optional.
  model: string; control: Control; picked: string[]; extraChecks: string[];
  // An executor for this run, empty for the default, and a switch for one model only.
  executor: string; oneModel: boolean;
  skipDefaultChecks: boolean; maxSteps: string; maxTime: string; goalFile: string; useFile: boolean;
  // Empty means the default monitor.
  monitor: string;
  // Visual goal images, as paths. Not remembered between visits.
  goalImages: string[];
  // Whether More options is open. Its options are used only when it is.
  moreOpen: boolean;
}

function loadBlank(): Draft {
  return {
    goalImages: [],
    goal: "", workdir: "", model: "", control: "default", picked: [], monitor: "", executor: "", oneModel: false,
    extraChecks: [], skipDefaultChecks: false, maxSteps: "", maxTime: "", goalFile: "", useFile: false, moreOpen: false,
  };
}

function loadDraft(): Draft {
  // The work folder is never remembered: it starts empty and means the Desktop.
  const { workdir: _old, ...saved } = JSON.parse(localStorage.getItem("draft2") || "{}");
  return {
    goalImages: [],
    goal: "", workdir: "", model: "", control: "default", picked: [], monitor: "", executor: "", oneModel: false,
    extraChecks: [], skipDefaultChecks: false, maxSteps: "", maxTime: "", goalFile: "", useFile: false, moreOpen: false,
    ...saved,
  };
}

export function newRunView(app: App): HTMLElement {
  const d = loadDraft();
  const save = () => localStorage.setItem("draft2", JSON.stringify({ ...d, picked: [], workdir: undefined, goalImages: undefined }));
  let providers: Provider[] = [];
  let defaults: Defaults | null = null;
  let starting = false;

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
    if (!defaults) return;
    const model = defaults.model ? describe(defaults.model, providers).name : null;
    const control = defaults.allow_control ? "may use the mouse and keyboard in the apps you approved" : "looks but does not touch your apps";
    const checks = defaults.checks.length ? `runs ${defaults.checks.length === 1 ? "1 check" : `${defaults.checks.length} checks`} before it calls the work done` : "has no checks of its own, so it stops when the model says it is done";
    const folder = d.workdir.trim() ? d.workdir.trim() : `${app.overview.desktop_dir} (your Desktop)`;
    const executor = defaults.executor ? describe(defaults.executor, providers).name : null;
    const who = executor ? `Plans with ${model} and hands the work to ${executor}` : `Uses ${model}`;
    clear(summary, model
      ? `${who}, works in ${folder}, ${control}, and ${checks}. Change these in Settings.`
      : h("span.err", "Pick a default model in Settings, or choose one under More options."));
  }

  Promise.all([api.models(), api.settings(), api.defaults()]).then(([models, settings, def]) => {
    providers = settings.providers;
    defaults = def;
    suggestions = models;
    modelPick.update();
    executorPick.update();
    showModelHint();
    showExecutorHint();
    describeDefaults();
  }).catch((e) => clear(summary, h("span.err", errorText(e))));

  // ----- start -----
  const startBtn = h("button.btn.btn-dark.btn-big", { onclick: start }, "Start");
  async function start() {
    if (starting) return;
    clear(errorBox);
    // A closed More options panel stands for no changes, so nothing hidden is applied.
    const o: Draft = d.moreOpen ? d : { ...loadBlank(), goal: d.goal, goalFile: d.goalFile, useFile: d.useFile, workdir: d.workdir, goalImages: d.goalImages };
    const def: Defaults = defaults || { model: null, executor: null, allow_control: false, apps: [], windows: [], full_desktop: false, checks: [], visual_checks: [], max_steps: null, max_time: null, git_checkpoints: false, compact_at: null, when_stuck: "normal", monitor: "primary", no_research: false };
    const extra = o.extraChecks.map((c) => c.trim()).filter(Boolean);
    const picked = o.control === "off" ? [] : o.picked;
    const request: StartRequest = {
      goal: d.useFile ? undefined : d.goal,
      goal_file: d.useFile ? d.goalFile : undefined,
      model: o.model || undefined,
      workdir: d.workdir,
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
    };
    const problem = keyProblem(o.model || defaults?.model || "", providers)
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
    h("div.label", "Visual goal ", h("span.mute", "(optional)")),
    h("div.goal-drop-row",
      h("button.btn.btn-line", { type: "button", onclick: async () => {
        const picked = await open({ multiple: true, filters: [{ name: "Images", extensions: IMAGE_EXT }] });
        if (Array.isArray(picked)) addImages(picked);
        else if (typeof picked === "string") addImages([picked]);
      } }, "Add visual goal images"),
      h("span.hint", "Or drag images here. Each one is copied into the run's folder, shown to the model with the goal, and checked against the screen.")),
    goalThumbs);
  renderGoalImages();
  getCurrentWebview().onDragDropEvent((event) => {
    const payload = event.payload;
    if (payload.type === "enter" || payload.type === "over") goalDrop.classList.add("over");
    else goalDrop.classList.remove("over");
    if (payload.type === "drop") addImages(payload.paths);
  }).then((unlisten) => app.onLeave(unlisten)).catch(() => {});
  // ----- more options -----
  const appBox = h("div");
  async function pickApps() {
    clear(appBox, h("div.hint", "Reading open windows\u2026"));
    try {
      const wins: WindowInfo[] = (await api.windows()).windows.filter((w) => w.title && w.title !== "MakingRest");
      const apps = [...new Set(wins.map((w) => w.process_name))].sort();
      clear(appBox, h("div.win-list", apps.map((name) => {
        const box = h("input", { type: "checkbox", checked: d.picked.includes(name) }) as HTMLInputElement;
        const title = wins.find((w) => w.process_name === name)?.title || "";
        return h("label.win", { onchange: () => { d.picked = box.checked ? [...d.picked, name] : d.picked.filter((x) => x !== name); } },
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
      h(`button${d.control === value ? ".on" : ""}`, { onclick: () => { d.control = value; save(); renderControl(); } }, text);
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
          placeholder: "Tell it what you want done, in your own words. For example: make the settings page match the mockup and keep the tests passing.",
          value: d.goal,
          oninput: (e: Event) => { d.goal = (e.target as HTMLTextAreaElement).value; save(); },
          onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) start(); },
        }));
  }
  renderGoal();

  const workdirInput = h("input.mono", { type: "text", value: d.workdir, placeholder: "Desktop (default)", oninput: (e: Event) => { d.workdir = (e.target as HTMLInputElement).value; save(); describeDefaults(); } }) as HTMLInputElement;

  const more = h("details.more", {
      open: d.moreOpen,
      ontoggle: (e: Event) => { d.moreOpen = (e.target as HTMLDetailsElement).open; save(); showModelHint(); showExecutorHint(); },
    },
    h("summary", "More options for this run"),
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
    h("header.head",
      h("div", h("div.label", "New run"), h("h1", "What should it ", h("em", "get done?")),
        h("p.lede", "Describe the result you want. MakingRest keeps working until its checks pass, not just until the model says it is finished."))),
    h("div.simple",
      goalBox,
      goalDrop,      h("div.field", h("div.label", "Work folder ", h("span.mute", "(optional)")),
        h("div.inline", workdirInput,
          h("button.btn.btn-line", { onclick: async () => {
            const f = await open({ directory: true, multiple: false, defaultPath: d.workdir || app.overview.desktop_dir });
            if (typeof f === "string") { d.workdir = f; workdirInput.value = f; save(); describeDefaults(); }
          } }, "Choose folder")),
        h("div.hint", "Where it may read and write files. Leave it empty to use your Desktop.")),
      h("div.start-row", startBtn, summary),
      errorBox,
      more,
    ),
  );
  return page;
}
