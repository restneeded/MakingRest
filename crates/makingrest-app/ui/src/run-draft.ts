// What the New run screen holds, and the request it starts a run with. Pure, so it is tested
// without a page.
import type { Defaults, StartRequest } from "./api.ts";

export type Control = "default" | "on" | "off";

export interface Draft {
  goal: string; workdir: string; gameDir: string;
  // Options, all optional.
  model: string; control: Control; picked: string[]; extraChecks: string[];
  // Multi-model splits this run between a planner and an executor. Not remembered between
  // visits, so every run starts with one model. The executor is, empty for the saved one.
  multiModel: boolean; executor: string;
  skipDefaultChecks: boolean; maxSteps: string; maxTime: string; goalFile: string; useFile: boolean;
  // Empty means the default monitor.
  monitor: string;
  // Workbench mode, overlay menu template, and game profile for this run. They live
  // under Cheat Bench.
  mode: string; menuTemplate: string; gameId: string;
  // Trusted overlay provider for an External run: nvidia, steelseries, or discord.
  overlayProvider: string;
  // Runtime memory driver for an External cheat: process or ironshield.
  runtimeDriver: string;
  // For a DMA run through the paired agent with a screen: the game program and folder on
  // the paired PC, as full paths there, or this PC's screen instead. Under Cheat Bench.
  remoteTarget: string; remoteGameDir: string; localDesktop: boolean;
  // Visual goal images, as paths. Not remembered between visits.
  goalImages: string[];
  // Whether Options is open. Its options are used only when it is.
  moreOpen: boolean;
}

export function blankDraft(): Draft {
  return {
    goalImages: [],
    goal: "", workdir: "", gameDir: "", model: "", control: "default", picked: [], monitor: "", multiModel: false, executor: "",
    mode: "external", menuTemplate: "default", gameId: "", overlayProvider: "nvidia", runtimeDriver: "",
    remoteTarget: "", remoteGameDir: "", localDesktop: false,
    extraChecks: [], skipDefaultChecks: false, maxSteps: "", maxTime: "", goalFile: "", useFile: false, moreOpen: false,
  };
}

/** The draft a saved text stands for, or a blank one when there is none or it is corrupted. */
export function parseDraft(raw: string | null): Draft {
  // The work folder is never remembered: it starts empty and means the Desktop. Neither is
  // Multi-model, nor the switch older drafts had for one model only.
  let saved: Partial<Draft> = {};
  try {
    const { workdir: _old, multiModel: _multi, oneModel: _one, ...rest } = JSON.parse(raw || "{}");
    saved = rest;
  } catch { /* Start with a clean draft after corrupted local storage. */ }
  const draft: Draft = { ...blankDraft(), ...saved };
  if (!["external", "internal", "dma"].includes(draft.mode)) draft.mode = "external";
  if (draft.menuTemplate == null) draft.menuTemplate = "default";
  if (typeof draft.gameId !== "string") draft.gameId = "";
  if (typeof draft.gameDir !== "string") draft.gameDir = "";
  if (!["nvidia", "steelseries", "discord"].includes(draft.overlayProvider)) draft.overlayProvider = "nvidia";
  if (typeof draft.runtimeDriver !== "string" || draft.runtimeDriver === "process" || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(draft.runtimeDriver)) draft.runtimeDriver = "";
  if (typeof draft.remoteTarget !== "string") draft.remoteTarget = "";
  if (typeof draft.remoteGameDir !== "string") draft.remoteGameDir = "";
  draft.localDesktop = draft.localDesktop === true;
  return draft;
}

/** Whether this run is a DMA run through the paired agent that asks for a screen: its
 *  own approved apps, or the default apps, windows, or full desktop. */
export function pairedScreen(d: Draft, defaults: Defaults | null): boolean {
  if (d.mode !== "dma" || !defaults || defaults.dma_paired === false) return false;
  const picked = d.moreOpen && d.control !== "off" ? d.picked : [];
  return picked.length > 0 || defaults.apps.length > 0 || defaults.windows.length > 0 || defaults.full_desktop;
}

/** The request a draft stands for. `defaults` is null until they have loaded. */
export function startRequest(d: Draft, defaults: Defaults | null): StartRequest {
  // A closed Options panel stands for no changes, so nothing hidden is applied.
  const o: Draft = d.moreOpen ? d : { ...blankDraft(), goal: d.goal, goalFile: d.goalFile, useFile: d.useFile, workdir: d.workdir, goalImages: d.goalImages };
  const def: Defaults = defaults || { model: null, executor: null, effort: null, executor_effort: null, allow_control: false, apps: [], windows: [], full_desktop: false, checks: [], visual_checks: [], max_steps: null, max_time: null, git_checkpoints: false, compact_at: null, when_stuck: "normal", monitor: "primary", no_research: false, no_git: false, github_writes: false, memory_enabled: true, memory_curate: "balanced", capture_self_admissions: true, capture_corrections: true, capture_wins: true, scan_project: true, memory_budget: "normal", workbench_mode: "external", dma_paired: true };
  const extra = o.extraChecks.map((c) => c.trim()).filter(Boolean);
  const picked = o.control === "off" ? [] : o.picked;
  // The paired PC's game goes only with the run that shows its fields, and never hidden.
  const paired = pairedScreen(d, defaults);
  // A saved executor is used only by a run that asks for Multi-model.
  const executor = (o.multiModel && (o.executor || def.executor)) || undefined;
  const onPaired = paired && !d.localDesktop;
  const remoteTarget = onPaired ? d.remoteTarget.trim() : "";
  const remoteGameDir = onPaired ? d.remoteGameDir.trim() : "";
  return {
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
    executor,
    no_executor: !executor,
    mode: d.mode || "external",
    overlay_provider: d.mode === "external" && d.overlayProvider ? d.overlayProvider : undefined,
    runtime_driver: d.mode === "external" && d.runtimeDriver ? d.runtimeDriver : undefined,
    menu_template: d.menuTemplate || undefined,
    game_id: d.gameId ? d.gameId : undefined,
    remote_target: remoteTarget || undefined,
    remote_game_dir: remoteGameDir || undefined,
    local_desktop: paired && d.localDesktop ? true : undefined,
  };
}
