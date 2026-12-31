// The request a New run draft stands for, and when it asks for the paired PC's game.
import test from "node:test";
import assert from "node:assert/strict";
import type { Defaults } from "./api.ts";
import { blankDraft, pairedScreen, startRequest, type Draft } from "./run-draft.ts";

const draft = (over: Partial<Draft> = {}): Draft => ({ ...blankDraft(), ...over });
const defaults = (over: Partial<Defaults> = {}): Defaults => ({
  model: null, executor: null, effort: null, executor_effort: null, allow_control: false,
  apps: [], windows: [], full_desktop: false, checks: [], visual_checks: [], max_steps: null, max_time: null,
  git_checkpoints: false, compact_at: null, when_stuck: "normal", monitor: "primary",
  no_research: false, no_git: false, github_writes: false, memory_enabled: true, memory_curate: "balanced",
  capture_self_admissions: true, capture_corrections: true, capture_wins: true, scan_project: true,
  memory_budget: "normal", workbench_mode: "external", dma_paired: true, ...over,
});
const withScreen = defaults({ apps: ["game.exe"] });
const paths = { remoteTarget: " C:\\Games\\Demo\\demo.exe ", remoteGameDir: " C:\\Games\\Demo " };

/** Every option set, as an open Options panel leaves them. */
const options: Partial<Draft> = {
  model: "fake", multiModel: true, executor: "venice:qwen-4-max", control: "on", picked: ["tool.exe"], extraChecks: [" npm test ", " "],
  skipDefaultChecks: true, maxSteps: "40", maxTime: " 30m ", monitor: "2",
};
/** What a run sends when no option is changed. */
const unchanged = {
  model: undefined, executor: undefined, no_executor: true, verify: [], visual: [], windows: [], processes: [],
  full_screen: false, allow_control: false, no_allow_control: false, no_default_checks: false,
  max_steps: undefined, max_time: undefined, git_checkpoints: false, monitor: undefined, overlay_provider: "nvidia", runtime_driver: undefined,
};
const unpaired = { remote_target: undefined, remote_game_dir: undefined, local_desktop: undefined };

test("without a paired screen, cheat modes keep their own overlay routing", () => {
  const same = { goal: "Build it", workdir: "C:\\Work", gameDir: "D:\\Game", gameId: "g2", menuTemplate: "mine", goalImages: ["a.png"], ...paths };
  for (const mode of ["external", "internal", "dma"]) {
    assert.deepEqual(startRequest(draft({ ...same, mode }), defaults()), {
      ...unchanged, ...unpaired, mode, overlay_provider: mode === "external" ? "nvidia" : undefined, runtime_driver: undefined, goal: "Build it", goal_file: undefined, workdir: "C:\\Work", game_dir: "D:\\Game",
      game_id: "g2", menu_template: "mine", goal_images: ["a.png"],
    });
  }
});

test("an external or internal run never sends what the draft keeps for the paired PC", () => {
  for (const mode of ["external", "internal"]) for (const localDesktop of [false, true]) {
    const request = startRequest(draft({ mode, localDesktop, ...paths }), withScreen);
    assert.deepEqual([request.remote_target, request.remote_game_dir, request.local_desktop], [undefined, undefined, undefined]);
  }
});

test("only a DMA run through the paired agent with a screen has a paired screen", () => {
  const dma = (over: Partial<Draft> = {}) => draft({ mode: "dma", ...over });
  assert.equal(pairedScreen(dma(), null), false);
  assert.equal(pairedScreen(dma(), defaults()), false);
  assert.equal(pairedScreen(dma(), { ...withScreen, dma_paired: false }), false);
  for (const screen of [{ apps: ["game.exe"] }, { windows: ["Demo"] }, { full_desktop: true }]) {
    assert.equal(pairedScreen(dma(), defaults(screen)), true, JSON.stringify(screen));
    for (const mode of ["external", "internal"]) assert.equal(pairedScreen(draft({ mode }), defaults(screen)), false);
  }
  // An older backend does not say whether the run is paired, which counts as paired.
  assert.equal(pairedScreen(dma(), { ...withScreen, dma_paired: undefined }), true);

  const picked = ["game.exe"];
  assert.equal(pairedScreen(dma({ picked, moreOpen: true }), defaults()), true);
  assert.equal(pairedScreen(dma({ picked, moreOpen: false }), defaults()), false);
  // Turning control off drops the run's own apps, and leaves the default ones.
  assert.equal(pairedScreen(dma({ picked, moreOpen: true, control: "off" }), defaults()), false);
  assert.equal(pairedScreen(dma({ picked, moreOpen: true, control: "off" }), withScreen), true);
});

test("a paired DMA run sends its trimmed paths, or this PC's screen instead of them", () => {
  const sent = (over: Partial<Draft>) => {
    const { remote_target, remote_game_dir, local_desktop } = startRequest(draft({ mode: "dma", ...over }), withScreen);
    return { remote_target, remote_game_dir, local_desktop };
  };
  assert.deepEqual(sent(paths), { remote_target: "C:\\Games\\Demo\\demo.exe", remote_game_dir: "C:\\Games\\Demo", local_desktop: undefined });
  assert.deepEqual(sent({ ...paths, localDesktop: true }), { ...unpaired, local_desktop: true });
  assert.deepEqual(sent({ remoteTarget: " " }), unpaired);
});

test("an External run sends only its trusted overlay provider", () => {
  for (const provider of ["nvidia", "steelseries", "discord"]) {
    const request = startRequest(draft({ mode: "external", overlayProvider: provider }), defaults());
    assert.equal(request.overlay_provider, provider);
  }
  for (const mode of ["internal", "dma"]) {
    assert.equal(startRequest(draft({ mode, overlayProvider: "nvidia" }), defaults()).overlay_provider, undefined);
  }
  assert.equal(startRequest(draft({ mode: "external" }), defaults()).overlay_provider, "nvidia");
});

test("an External run sends only its runtime memory driver", () => {
  for (const driver of ["ironshield", "personal_runtime"]) {
    const request = startRequest(draft({ mode: "external", runtimeDriver: driver }), defaults());
    assert.equal(request.runtime_driver, driver);
  }
  for (const mode of ["internal", "dma"]) {
    assert.equal(startRequest(draft({ mode, runtimeDriver: "ironshield" }), defaults()).runtime_driver, undefined);
  }
  assert.equal(startRequest(draft({ mode: "external" }), defaults()).runtime_driver, undefined);
});

test("closed Options sends none of its options, and keeps the rest of the draft", () => {
  const kept = { goal: "Build it", workdir: "C:\\Work", gameDir: "D:\\Game", mode: "internal", menuTemplate: "", gameId: "none", goalImages: ["a.png"] };
  const def = defaults({ apps: ["game.exe"], checks: ["cargo test"] });
  const base = {
    ...unpaired, goal: "Build it", goal_file: undefined, workdir: "C:\\Work", game_dir: "D:\\Game",
    mode: "internal", overlay_provider: undefined, runtime_driver: undefined, menu_template: undefined, game_id: "none", goal_images: ["a.png"],
  };
  assert.deepEqual(startRequest(draft({ ...kept, ...options }), { ...def, executor: "saved:executor" }), { ...unchanged, ...base });
  assert.deepEqual(startRequest(draft({ ...kept, ...options, moreOpen: true }), def), {
    ...base, model: "fake", executor: "venice:qwen-4-max", no_executor: false, verify: ["npm test"], visual: [],
    windows: [], processes: ["game.exe", "tool.exe"], full_screen: false, allow_control: true, no_allow_control: false,
    no_default_checks: true, max_steps: 40, max_time: "30m", git_checkpoints: false, monitor: "2", overlay_provider: undefined, runtime_driver: undefined,
  });
});

test("a goal file is sent instead of the goal, with Options open or closed", () => {
  for (const moreOpen of [false, true]) {
    const request = startRequest(draft({ goal: "Build it", goalFile: "C:\\goal.json", useFile: true, moreOpen }), null);
    assert.deepEqual([request.goal, request.goal_file], [undefined, "C:\\goal.json"]);
  }
});

test("extra checks and approved apps are sent with the defaults they add to", () => {
  const def = defaults({ apps: ["game.exe"], windows: ["Demo"], full_desktop: true, checks: ["cargo test"], visual_checks: ["It opens"] });
  const open = (over: Partial<Draft>) => startRequest(draft({ moreOpen: true, ...over }), def);

  const checks = open({ extraChecks: [" npm test ", ""] });
  assert.deepEqual([checks.verify, checks.visual], [["cargo test", "npm test"], ["It opens"]]);
  const only = open({ extraChecks: ["npm test"], skipDefaultChecks: true });
  assert.deepEqual([only.verify, only.visual, only.no_default_checks], [["npm test"], [], true]);

  const apps = open({ picked: ["tool.exe", "game.exe"] });
  assert.deepEqual([apps.processes, apps.windows, apps.full_screen], [["game.exe", "tool.exe"], ["Demo"], true]);
  const off = open({ picked: ["tool.exe"], control: "off" });
  assert.deepEqual([off.processes, off.windows, off.full_screen, off.no_allow_control], [[], [], false, true]);
});

test("a run has one model unless Multi-model is on, whatever executor is saved", () => {
  const def = defaults({ executor: "saved:executor" });
  const sent = (over: Partial<Draft>, from: Defaults | null = def) => {
    const request = startRequest(draft(over), from);
    return [request.executor, request.no_executor];
  };
  assert.deepEqual(sent({}), [undefined, true]);
  assert.deepEqual(sent({ moreOpen: true }), [undefined, true]);
  assert.deepEqual(sent({ moreOpen: true, executor: "fake" }), [undefined, true]);
  assert.deepEqual(sent({ moreOpen: true, multiModel: true }), ["saved:executor", false]);
  assert.deepEqual(sent({ moreOpen: true, multiModel: true, executor: "fake" }), ["fake", false]);
  // Closed Options, or no executor to use, leaves one model.
  assert.deepEqual(sent({ multiModel: true, executor: "fake" }), [undefined, true]);
  assert.deepEqual(sent({ moreOpen: true, multiModel: true }, null), [undefined, true]);
});
