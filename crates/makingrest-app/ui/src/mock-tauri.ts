// Development browser preview, enabled by main.ts only with ?mock=1.
import type { ClaudeSetup, InterviewQuestion, MenuTemplate, RunInterviewRequest, RunInterviewResult, StartRequest, UpdateStatus } from "./api";
import { mockMenus } from "./mock-menus.ts";
import { TITLE_MAX } from "./run-state.ts";

const defaults = {
  model: "openrouter:test", executor: null, effort: null, executor_effort: null,
  allow_control: false, apps: [], windows: [], full_desktop: false, checks: [], visual_checks: [],
  max_steps: null, max_time: null, git_checkpoints: false, compact_at: null, when_stuck: "normal",
  monitor: "primary", no_research: false, no_git: false, github_writes: false, memory_enabled: true,
  memory_curate: "balanced", capture_self_admissions: true, capture_corrections: true,
  capture_wins: true, scan_project: true, memory_budget: "normal", workbench_mode: "external",
  dma_paired: true,
};
const provider = {
  name: "openrouter", kind: "openai", base_url: "https://openrouter.ai/api/v1",
  api_key_env: "OPENROUTER_API_KEY", key_set: true, key_source: "saved", from_config: false, about: "OpenRouter",
};
const settings = {
  state_dir: "C:\\MakingRest", config_path: "C:\\MakingRest\\config.toml", config_from_env: false,
  config_exists: true, raw: "", parse_error: null, default_model: "openrouter:test", compact_at: null,
  memory_path: "C:\\memory.db", memory_path_set: false, models: ["openrouter:test"], providers: [provider],
  key_store: "Windows Credential Manager", can_save_keys: true, search_keys: [],
  github_key: { name: "github", label: "GitHub", api_key_env: "GITHUB_TOKEN", key_set: false, key_source: "missing", about: "GitHub" },
};
const menu: MenuTemplate = {
  schema: 2, id: "default", name: "Default menu", canvas: { width: 460, height: 560 },
  style: { background: "#0E0E10", panel: "#17171A", text: "#F2F2F0", accent: "#D7C7A3", radius: 6, opacity: .94 },
  widgets: [
    { id: "panel", kind: "panel", label: "Panel", x: 20, y: 20, w: 420, h: 520, z: 0 },
    { id: "group", kind: "group", label: "Player", x: 45, y: 55, w: 370, h: 160, z: 1 },
    { id: "health", kind: "checkbox", label: "Infinite health", x: 65, y: 100, w: 200, h: 28, z: 3, default: true },
    { id: "speed", kind: "slider", label: "Walk speed", x: 65, y: 155, w: 260, h: 36, z: 3, default: 2, min: 1, max: 10 },
  ],
};
const menus = mockMenus([menu], settings.default_model);
const tokens = {
  totals: { input: 0, output: 0, cached: 0, requests: 0, cost_micros: 0, unpriced: 0 },
  context_tokens: 0, context_limit: null, compact_at: null,
  memory: { start: 0, step: 0, stuck: 0, compaction: 0, pull: 0, game: 0, profile: 0, injections: 0 },
};
const runSummary = {
  id: "demo-run", title: null as string | null, goal: "Create a player cheat menu", status: "verified", detail: null,
  model: "openrouter:test", workdir: "C:\\Projects\\Demo", game_dir: "C:\\Games\\Demo", project: "Demo", started_ms: Date.now() - 8000,
  last_event_ms: Date.now(), steps: 2, tool_calls: 1, checks_total: 1, checks_passed: 1,
  resumable: true, live: false, end: "verified", max_steps: null, max_wall_secs: null, tokens, roles: [], executor: null,
  metrics: {
    steps: 2, model_calls: 2, delegated_model_calls: 0, tool_calls: 1, delegated_tool_calls: 0,
    compactions: 0, delegated_runs: 0, sessions: 1, active_ms: 8000,
  },
};
// A run that ended on its step limit, which needs a new one to go on.
const spentSummary = {
  ...runSummary, id: "demo-spent", goal: "Map the player structure", status: "stopped", end: "step_budget",
  steps: 50, tool_calls: 61, checks_passed: 0, max_steps: 50, max_wall_secs: 7200,
  // A DMA run through the paired agent, with the paired PC's game it may start.
  workbench_mode: "dma", remote_target: "C:\\Games\\Demo\\demo.exe", remote_game_dir: "C:\\Games\\Demo",
  metrics: {
    steps: 50, model_calls: 180, delegated_model_calls: 130, tool_calls: 420, delegated_tool_calls: 359,
    compactions: 2, delegated_runs: 6, sessions: 2, active_ms: 3_725_000,
  },
};
const runDetail = {
  summary: runSummary,
  events: [
    { seq: 0, at_ms: Date.now() - 8000, kind: "run_started", data: { model: "openrouter:test" } },
    { seq: 1, at_ms: Date.now() - 7900, kind: "goal", data: { goal: "Create a player cheat menu" } },
    { seq: 2, at_ms: Date.now() - 7800, kind: "run_finished", data: { outcome: "verified", summary: "Menu created" } },
  ],
  tasks: [{ id: 1, description: "Menu builds", check: "cheat build succeeds", status: "verified", attempts: 0, last_output: null }],
  screens: [], memory: [], output: null, run_dir: "C:\\MakingRest\\runs\\demo-run", queued: [], draft: null, stamp: "demo",
};
const spentDetail = {
  ...runDetail, summary: spentSummary, tasks: [], run_dir: "C:\\MakingRest\\runs\\demo-spent",
  events: [
    { seq: 0, at_ms: Date.now() - 8000, kind: "run_started", data: { model: "openrouter:test" } },
    { seq: 1, at_ms: Date.now() - 7800, kind: "run_ended", data: { end: "step_budget", steps: 50, tool_calls: 61 } },
  ],
};

// An update that downloads a quarter each time it is asked about. The preview cannot install it.
const update: UpdateStatus = {
  supported: true, phase: "idle", current: "2.1.0", latest: null, received: 0, size: 444_994_876, error: null, last: null,
};
function updateStep(): UpdateStatus {
  if (update.phase === "downloading") {
    update.received = Math.min(update.size, update.received + update.size / 4);
    if (update.received === update.size) update.phase = "ready";
  } else if (update.phase === "cancelling") Object.assign(update, { phase: "available", received: 0 });
  return { ...update };
}

// A setup that goes one step on each time it is asked about.
const claude: ClaudeSetup = { state: "not_installed", version: null, plan: null, account: null, working: false };
function claudeStep(): ClaudeSetup {
  const now = { ...claude };
  if (claude.working) Object.assign(claude, claude.state === "not_installed"
    ? { state: "not_signed_in", version: "2.1.358" } : { state: "ready", plan: "pro", account: "plan", working: false });
  return now;
}

const drivers = [
  { id: "process", name: "Process", adapter: "process", source: "builtin" },
  { id: "ironshield", name: "Ironshield", adapter: "ironshield", source: "builtin" },
];

const INTENTS = ["cheat", "other_work"];

// An interview without a model: it asks what the run is for, then for the mode (of a cheat) and the
// work folder once, then for what is still missing, and gives the request with the answers in it.
function interview({ request, answers }: RunInterviewRequest): RunInterviewResult {
  const next: StartRequest = { ...request };
  const given: Record<string, string | undefined> = Object.fromEntries(answers.map((a) => [a.id, a.value.trim()]));
  if (given.goal) next.goal = given.goal;
  if (given.work_intent) next.work_intent = given.work_intent;
  if (given.mode) next.mode = given.mode;
  if (given.workdir) next.workdir = given.workdir;
  if (given.runtime_driver) next.runtime_driver = given.runtime_driver;
  if (next.mode !== "external") next.runtime_driver = next.overlay_provider = undefined;
  const otherWork = next.work_intent === "other_work";
  if (otherWork) Object.assign(next, {
    game_dir: "", mode: undefined, runtime_driver: undefined, overlay_provider: undefined, menu_template: undefined,
    game_id: undefined, remote_target: undefined, remote_game_dir: undefined, local_desktop: undefined,
  });

  const questions: InterviewQuestion[] = [];
  if (!next.goal?.trim() && !next.goal_file) questions.push({ id: "goal", prompt: "What should the run get done?", options: [] });
  else if (!INTENTS.includes(next.work_intent ?? "")) questions.push({
    id: "work_intent", prompt: "Is this run for a game cheat or other work?", options: INTENTS,
  });
  // An empty answer is the default, so these are asked only until they have one.
  else if (given.workdir === undefined) {
    if (!otherWork) questions.push({ id: "mode", prompt: "Which mode should the run use?", options: ["external", "internal", "dma"] });
    questions.push({ id: "workdir", prompt: "Which folder should it work in? Leave it empty for the Desktop.", options: [] });
  } else if (next.mode === "external" && !next.runtime_driver) questions.push({
    id: "runtime_driver", prompt: "External mode needs a runtime driver. Which one should it use?", options: drivers.map((d) => d.id),
  });
  return questions.length ? { action: "ask", questions } : { action: "start", request: next };
}

Object.assign(window, {
  __TAURI_INTERNALS__: {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
    transformCallback: () => 1,
    unregisterCallback: () => {},
    convertFileSrc: (path: string) => path,
    invoke: async (command: string, args?: any) => {
      if (command.startsWith("plugin:event|")) return 1;
      if (menus[command]) return menus[command](args);
      switch (command) {
        case "overview": return { version: "2.1.0", state_dir: "C:\\MakingRest", cli: "makingrest.exe", desktop_dir: "Desktop", platform: "windows" };
        case "list_runs": return [runSummary, spentSummary];
        case "active_runs": return [];
        case "run_detail": return args?.id === spentSummary.id ? spentDetail : runDetail;
        case "rename_run": {
          const title = [...String(args.title).trim()].slice(0, TITLE_MAX).join("").trim() || null;
          for (const run of [runSummary, spentSummary]) if (run.id === args.id) run.title = title;
          return title;
        }
        case "run_interview": return interview(args.request);
        case "start_run": return runSummary.id;
        case "watch_run": return new Promise(() => {});
        case "run_draft": return { draft: null, stamp: "demo" };
        case "model_suggestions": return ["openrouter:test"];
        case "settings": return settings;
        case "get_defaults": return defaults;
        case "memory_games": case "memory_projects": case "memory_list": return [];
        case "list_models": return [];
        case "agent_status": return { paired: false, reachable: false };
        case "list_monitors": return [{ index: 0, name: "DISPLAY1", friendly_name: "Primary", id: "0", bounds: { x: 0, y: 0, width: 1920, height: 1080 }, scale: 1, primary: true }];
        case "list_windows": return { windows: [] };
        case "readiness": return { ready: true, summary: "Ready", checked_at_ms: Date.now(), items: [] };
        case "runtime_drivers": return { drivers, broken: [] };
        case "claude_status": return claudeStep();
        case "claude_setup": claude.working = true; return { ...claude };
        case "update_status": return updateStep();
        case "update_check": return { ...Object.assign(update, { phase: "available", latest: "2.1.0", error: null }) };
        case "update_download": return { ...Object.assign(update, { phase: "downloading", received: 0 }) };
        case "update_cancel": return { ...Object.assign(update, { phase: "cancelling" }) };
        case "update_install": throw "The preview cannot install an update.";
        default: return null;
      }
    },
  },
  __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
});
localStorage.setItem("makingrest.onboarding", "1");
