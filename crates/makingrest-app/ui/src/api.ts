// Typed wrappers for the commands in src/commands.rs.
import { invoke } from "@tauri-apps/api/core";
import { setClaudeState } from "./models";
import type { ResumeChanges, RunMetrics } from "./run-state.ts";

export interface Overview { version: string; state_dir: string; cli: string | null; desktop_dir: string; platform: string; }
export interface TokenStats {
  totals: {
    input: number; output: number; cached: number; requests: number;
    /** Cost of the calls whose cost is known, in millionths of a US dollar. */
    cost_micros: number;
    /** Calls whose cost is not known. */
    unpriced: number;
  };
  /** Tokens in the conversation now. */
  context_tokens: number;
  context_limit: number | null;
  compact_at: number | null;
  /** Memory text put in front of the model, by phase. */
  memory: { start: number; step: number; stuck: number; compaction: number; pull: number; game: number; profile: number; injections: number };
}
export type UpdatePhase = "idle" | "checking" | "current" | "available" | "downloading" | "cancelling" | "verifying" | "ready" | "installing";
export interface UpdateStatus {
  /** Whether this app can update itself: only the Windows app can. */
  supported: boolean;
  phase: UpdatePhase; current: string; latest: string | null;
  /** Bytes of the installer. */
  received: number; size: number;
  /** Why the last step did not work. */
  error: string | null;
  /** How the install that ended before this start of the app went. */
  last: LastInstall | null;
}
export interface LastInstall {
  version: string; ok: boolean;
  /** Why it failed, or what is not right although it worked. */
  message: string | null;
  /** The file with everything the installer said. */
  log: string;
}
export type ModeName = "external" | "internal" | "dma";
export interface ProfileItem { id: string; label: string; detail: string; }
export interface ProfileGroup { id: string; title: string; items: ProfileItem[]; }
export interface ProfileView {
  mode: ModeName; engine: string; anti_cheat: string; target_kind: string;
  tool_count: number; groups: ProfileGroup[]; hints: string[];
}
export interface DeleteRunOut { removed: boolean; }
export interface ClearRunsOut { removed: string[]; running: string[]; }
export interface RunSummary {
  /** The name a person gave the run, shown in place of the goal. */
  title?: string | null;
  id: string; goal: string; status: string; detail: string | null; model: string; workdir: string;
  project: string | null; started_ms: number; last_event_ms: number; steps: number; tool_calls: number;
  checks_total: number; checks_passed: number; resumable: boolean; live: boolean;
  /** The game install folder the run reads and never changes. */
  game_dir?: string | null;
  /** Why it last ended, such as step_budget, which `status` only calls stopped. */
  end: string | null;
  /** Both limits count the whole run, over all its sessions. */
  max_steps: number | null; max_wall_secs: number | null;
  metrics: RunMetrics;
  tokens: TokenStats;
  /** The executor model, when the run's model plans and hands the work to it. */
  executor: string | null;
  /** Tokens by role and model; more than one entry only when work was handed off. */
  roles: RoleTokens[];
  /** The run's cheat mode when it uses the workbench: external, internal, or dma. */
  workbench_mode?: string | null;
  /** The pinned menu template id, when the run has one. */
  menu_template?: string | null;
  /** For a DMA run through the paired agent: the game program and folder on the paired PC. */
  remote_target?: string | null;
  remote_game_dir?: string | null;
  /** The game profile the run was pointed at or detected. */
  game_id?: string | null;
  game?: string | null;
  target_hash?: string | null;
  /** The tools and guidance selected for the run. */
  profile?: ProfileView | null;
}
export interface RoleTokens { role: string; model: string; totals: TokenStats["totals"]; }
export interface PlanStep { title: string; detail?: string; checks?: string[]; status: "pending" | "running" | "done" | "failed" | "skipped"; }
export interface RunEvent { seq: number; at_ms: number; kind: string; data: any; }
export interface Task { id: number; description: string; check: string; status: string; attempts: number; last_output: string | null; }
export interface Memory {
  id: number; kind: string; status: string; scope: string; project_id: string | null; source: string; note: string; context: string;
  error: string | null; attempted_fix: string | null; outcome: string; confidence: number;
  confirmations: number; contradictions: number; shown: number; helped: number; misled: number;
  linked: number[]; created_ms: number; updated_ms: number;
  pinned: boolean; distinct_runs: number; last_used_ms: number | null; origin: string;
  topic: string | null; slot: string | null; why: string | null; paths: string[]; tokens: number;
  game_id: string | null; target_hash: string | null;
}
export interface MemoryProject { id: string; name: string; paths: string[]; scanned_ms: number | null; records: number; }
export interface CardSection { section: string; quota: number; }
export interface ProjectCard {
  text: string; tokens: number; limit: number;
  rows: { id: number; tokens: number; pinned: boolean; note: string }[];
  layout: CardSection[]; unused: string[];
}
export interface GameProfile {
  id: string; name: string; exe_name: string;
  engine: string | null; anti_cheat: string | null; preferred_mode: string | null; notes: string | null;
  created_at: number; updated_at: number;
}
export interface GamePatch {
  name?: string; exe_name?: string; engine?: string; anti_cheat?: string; preferred_mode?: string; notes?: string;
}
export interface GameTarget {
  game_id: string; target_hash: string; exe_path: string; arch: string | null; size: number;
  version_label: string | null; role: string; module: string; is_current: boolean; first_seen: number; last_seen: number;
}
export interface TargetFact {
  source: string; id: number; source_id: string; game_id: string | null; target_hash: string;
  kind: string; key: string; value: string; status: string; confidence: string | null;
  evidence: string | null; run_id: string | null; tool: string | null; updated_at: number;
  stale: boolean; stale_reason: string | null; outranked: boolean; conflict: boolean; is_current: boolean;
}
export interface TargetCrash {
  id: number; game_id: string | null; signature: string; target_hash: string | null;
  exception_code: number; exception_name: string; module: string; rva: number;
  root_cause: string | null; fix_status: string; dump_path: string | null; count: number;
  run_id: string | null; first_seen: number; last_seen: number;
}
export interface RecipeSlot { slot: string; record_id: number; action: string; context: string; confidence: number; updated_at: number; }
export interface GameRecipe {
  build: RecipeSlot | null; launch: RecipeSlot | null; verify: RecipeSlot | null; menu: RecipeSlot | null;
  mode: string | null; target_hash: string | null;
}
export interface GameBrief {
  game_id: string; game: string; target_hash: string | null; text: string; tokens: number; limit: number;
  facts_included: number; facts_omitted: number; crashes_included: number; crashes_omitted: number;
  records_included: number; records_omitted: number; stale_included: number; record_ids: number[];
}
export interface GameSummary {
  id: string; name: string; exe_name: string; engine: string | null; anti_cheat: string | null;
  preferred_mode: string | null; notes: string | null; current_hash: string | null; current_version: string | null;
  targets: number; facts: number; offsets: number; signatures: number; crashes: number; open_crashes: number;
  recipes: number; stale_facts: number; lessons: number; stale: boolean; last_seen: number | null; last_run_ms: number | null;
}
export interface GameDetail {
  profile: GameProfile; targets: GameTarget[]; facts: TargetFact[]; crashes: TargetCrash[];
  recipe: GameRecipe; records: Memory[]; brief: GameBrief; stale_facts: number; stale_targets: number;
}
export interface RunGameBrief {
  game: string; game_id: string | null; target_hash: string | null; tokens: number;
  facts: number; facts_omitted: number; stale: number; crashes: number; notes: number;
}
export interface RunMemory {
  phases: { phase: string; tokens: number; injections: number }[]; total_tokens: number;
  shown: { id: number; step: number; phase: string; tokens: number; kind: string; note: string; outcome: string }[];
  candidates: { step: number; signal: string; candidate: number | null; fate: string; record: number | null; note: string | null }[];
  game_id: string | null; game: string | null; target_hash: string | null; mode: string | null;
  game_brief: RunGameBrief | null; brief_preview: GameBrief | null;
  target_facts: TargetFact[]; target_crashes: TargetCrash[]; written: Memory[];
  profile?: ProfileView | null;
}
export interface PlaybookFilters {
  query?: string; game?: string; scope?: string; kind?: string; topic?: string; include_retired?: boolean;
}
export type MemoryOp = "pin" | "unpin" | "retire" | "restore" | "delete" | "purge";
export interface RunDetail {
  summary: RunSummary; events: RunEvent[]; tasks: Task[]; screens: string[]; memory: Memory[]; output: string | null; run_dir: string; queued: Queued[];
  /** The reply the model is writing now, while it streams. */
  draft: DraftView | null;
  /** Pass to `watch` to wait for the next change. */
  stamp: string;
  /** More events follow these: a long run is read a page at a time. */
  more?: boolean;
  /** Read with a tail: how many earlier events were left out. */
  skipped?: number;
  /** With `skipped`, the earlier events the newest part needs: the plan, and each
   *  still working executor's start and plan. */
  context?: RunEvent[];
}
export interface DraftView {
  step: number; thinking: string; text: string; tools: string[]; tool_input_chars: number; updated_ms: number;
  /** Set while an executor writes: which handed off piece of work. */
  executor?: number;
  /** The planner is answering that executor's question. */
  consult?: boolean;
}
export interface Queued { id: string; at_ms: number; text: string; }
export interface SendResult { queued: boolean; continued: boolean; }
export interface History { at_ms: number; change: string; reason: string; }
export interface Provider {
  name: string; kind: string; base_url: string | null; api_key_env: string | null; key_set: boolean;
  /** env, saved, missing, or none. The key itself never reaches the window. */
  key_source: "env" | "saved" | "missing" | "none" | "gh"; from_config: boolean; about: string;
}
export interface Settings {
  state_dir: string; config_path: string; config_from_env: boolean; config_exists: boolean; raw: string;
  parse_error: string | null; default_model: string | null; compact_at: number | null; memory_path: string;
  memory_path_set: boolean; models: string[]; providers: Provider[]; key_store: string; can_save_keys: boolean;
  search_keys: SearchKey[];
  github_key: SearchKey;
}
export interface SearchKey {
  name: string; label: string; api_key_env: string; key_set: boolean; key_source: "env" | "saved" | "missing" | "gh"; about: string;
}
export interface StartRequest {
  goal?: string; goal_file?: string; model?: string; workdir: string; game_dir: string; project?: string;
  verify: string[]; visual: string[]; windows: string[]; processes: string[]; full_screen: boolean;
  allow_control: boolean; judge_model?: string; max_steps?: number; max_time?: string; git_checkpoints: boolean;
  no_default_checks?: boolean; no_allow_control?: boolean; monitor?: string;
  goal_images?: string[];
  executor?: string; no_executor?: boolean;
  /** Declared intent: cheat or other_work. Required by the interview. */
  work_intent?: string;
  /** external, internal, or dma. */
  mode?: string;
  /** Trusted overlay provider for an External run: nvidia, steelseries, or discord. */
  overlay_provider?: string;
  /** Runtime memory driver for an External cheat: process or ironshield. */
  runtime_driver?: string;
  /** Saved overlay menu template id, pinned to this run. */
  menu_template?: string;
  /** Game profile id to preload; empty auto-detects from the first target. */
  game_id?: string;
  /** For a DMA run through the paired agent: the full path of the installed game program
   *  on the paired PC, which open_app may start. */
  remote_target?: string;
  /** For a DMA run through the paired agent: the game's install folder on the paired PC. */
  remote_game_dir?: string;
  /** Use this PC's screen even for a DMA run through the paired agent. */
  local_desktop?: boolean;
}
export interface RunInterviewAnswer { id: string; value: string; }
export interface RunInterviewRequest {
  request: StartRequest; answers: RunInterviewAnswer[];
  /** The questions were asked, so this call only applies the answers. */
  asked: boolean;
}
/** `options` is empty for a question answered with text. */
export interface InterviewQuestion { id: string; prompt: string; options: string[]; }
export type RunInterviewResult =
  | { action: "start"; request: StartRequest }
  | { action: "ask"; questions: InterviewQuestion[] };

export type MenuWidgetKind = "label" | "checkbox" | "slider" | "keybind" | "combo" | "button" | "separator" | "group" | "panel"
  | "tabs" | "int_slider" | "multi_select" | "color_picker" | "status";
export type MenuAlign = "left" | "center" | "right";
/** How a keybind uses its key; without one it is held. */
export type MenuKeyMode = "hold" | "toggle" | "always";
/** What a button does by itself, besides reporting its click. */
export type MenuAction = "close" | "reset" | "save" | "load";
/** The page of a tabs brick that a brick is on: the id of the tabs, and one of their options. */
export interface MenuPage { tabs: string; name: string; }
/** What has to hold for a brick to be shown or enabled: either what `control` is set to, or
 *  whether a game is attached. `is` is true or false for a checkbox or keybind (true without
 *  it), and an option of a combo, tabs, or multi-select (any without it, for the last). */
export interface MenuCondition { control?: string; is?: boolean | string; attached?: boolean; }
export interface MenuWidget {
  id: string; kind: MenuWidgetKind; label: string;
  x: number; y: number; w: number; h: number;
  group?: string; z?: number;
  default?: boolean | number | string | string[];
  min?: number; max?: number; step?: number;
  options?: string[]; key?: string; mode?: MenuKeyMode; action?: MenuAction;
  /** The name of the brick's member in the generated `State`. */
  bind?: string;
  color?: string; align?: MenuAlign;
  page?: MenuPage; visible_when?: MenuCondition; enabled_when?: MenuCondition;
}
export interface MenuCanvas { width: number; height: number; }
export interface MenuStyle {
  background: string; panel: string; text: string; accent: string;
  radius: number; opacity: number;
}
export interface MenuTemplate {
  schema: number; id: string; name: string;
  canvas: MenuCanvas; style: MenuStyle; widgets: MenuWidget[];
}
/** A saved file that is not a usable template. Its id is taken: saving under it replaces the file. */
export interface BrokenMenuTemplate { id: string; path: string; error: string; }
export interface MenuTemplateList { templates: MenuTemplate[]; broken: BrokenMenuTemplate[]; }
export interface RuntimeDriver { id: string; name: string; adapter: string; source: string; }
export interface BrokenRuntimeDriver { id: string; path: string; error: string; }
export interface RuntimeDriverList { drivers: RuntimeDriver[]; broken: BrokenRuntimeDriver[]; }
export interface UserRuntimeDriver { id: string; name: string; adapter: string; folder?: string; }
/** What the workbench found wrong with a saved template. `widget` is null for the template itself. */
export interface MenuCheck {
  diagnostics: { severity: "error" | "warning"; widget: string | null; field: string; message: string; }[];
}
export interface MenuAiMessage { role: "user" | "assistant"; content: string; }
export interface MenuAiRequest { messages: MenuAiMessage[]; template?: MenuTemplate | null; model?: string | null; }
export interface MenuAiResult { reply: string; template: MenuTemplate | null; model: string; }

export type ReadinessState = "ready" | "missing" | "stale" | "unavailable";
export interface ReadinessItem {
  id: string; title: string; state: ReadinessState;
  version?: string | null; detail: string;
  fix?: string | null; action?: string | null;
  required: boolean;
}
export interface ReadinessReport {
  ready: boolean; summary: string; checked_at_ms: number; items: ReadinessItem[];
}
export interface Defaults {
  model: string | null; executor: string | null;
  /** How hard each model thinks: low, medium, high, xhigh, or max. Null leaves it to the model. */
  effort: string | null; executor_effort: string | null;
  allow_control: boolean; apps: string[]; windows: string[]; full_desktop: boolean;
  checks: string[]; visual_checks: string[]; max_steps: number | null; max_time: string | null;
  git_checkpoints: boolean; compact_at: number | null; when_stuck: "early" | "normal" | "patient"; monitor: string;
  /** True keeps web_search and web_fetch away from the model. Research is on by default. */
  no_research: boolean;
  no_git: boolean;
  github_writes: boolean;
  memory_enabled: boolean;
  memory_curate: "off" | "rules" | "balanced" | "model";
  capture_self_admissions: boolean; capture_corrections: boolean; capture_wins: boolean;
  /** Read the project's files into memory on its first run and when they change. */
  scan_project: boolean;
  /** low, normal, and high scale all five budgets. custom means the file has its own numbers. */
  memory_budget: "low" | "normal" | "high" | "custom";
  /** Legacy default cheat mode from [workbench] mode; the New Run page chooses the mode now. */
  workbench_mode: string;
  /** Read only: a DMA run goes through the paired agent, so its game and screen are on the
   *  paired PC. Saving ignores it. */
  dma_paired?: boolean;
}
export interface AgentStatus {
  paired: boolean; reachable: boolean;
  status?: string; endpoint?: string; device_id?: string;
  agent_version?: string; protocol?: number; stale?: boolean;
  /** With status `awaiting_pairing`: the code of the pairing this app already started, if it is still good. */
  pair_code?: string | null;
  /** The address was paired before with another helper identity, so pairing again is the person's call. */
  identity_changed?: boolean;
  failure?: { code: string; message: string; fix: string };
  fix?: string;
}
export interface MonitorInfo {
  index: number; name: string; friendly_name: string; id: string;
  bounds: { x: number; y: number; width: number; height: number }; scale: number; primary: boolean;
}
export interface ModelEntry { id: string; name: string | null; note: string | null; }
export interface ProviderModels { provider: string; about: string; models: ModelEntry[]; error: string | null; note: string | null; }
export interface KeyTest { ok: boolean; message: string; }
export interface WindowInfo { id: number; title: string; process_name: string; minimized: boolean; foreground: boolean; }

/** Where the setup of Claude Code stands. */
export type ClaudeState = "not_installed" | "not_signed_in" | "ready" | "unknown";
/** What Claude Code is signed in with. Any of them works. */
export type ClaudeAccount = "plan" | "api_key" | "bedrock" | "vertex" | "foundry" | "other";
export type ClaudeStep = "install" | "sign_in";
export interface ClaudeSetup {
  state: ClaudeState; version: string | null; plan: string | null; account: ClaudeAccount | null;
  /** The setup terminal is still open. */
  working: boolean;
}

// The live model catalog is asked for once per session. Refresh and any key change ask again.
let catalogCache: Promise<ProviderModels[]> | null = null;

function noteClaude(setup: ClaudeSetup): ClaudeSetup {
  if (setClaudeState(setup.state)) catalogCache = null;
  return setup;
}

export const api = {
  catalog: (refresh = false) => {
    if (refresh || !catalogCache) {
      catalogCache = invoke<ProviderModels[]>("list_models", { refresh }).catch((e) => { catalogCache = null; throw e; });
    }
    return catalogCache;
  },
  overview: () => invoke<Overview>("overview"),
  runs: () => invoke<RunSummary[]>("list_runs"),
  activeRuns: () => invoke<RunSummary[]>("active_runs"),
  /** `tail` with `fromSeq` 0 reads only the newest that many events, from the end. */
  run: (id: string, fromSeq: number, tail?: number) => invoke<RunDetail>("run_detail", { id, fromSeq, tail: tail ?? null }),
  /** Resolves with the run's new stamp once something changes, or after about 15 seconds. */
  watch: (id: string, stamp: string) => invoke<string>("watch_run", { id, stamp }),
  draft: (id: string) => invoke<{ draft: DraftView | null; stamp: string }>("run_draft", { id }),
  /** One event's data with the whole of a tool result, for a call that was opened. */
  eventData: (id: string, seq: number) => invoke<any | null>("event_data", { id, seq }),
  /** A screenshot as a data URL, shrunk to at most `maxWidth` pixels wide. */
  screenshot: (id: string, name: string, maxWidth?: number) => invoke<string>("screenshot", { id, name, maxWidth }),
  /** Checks a request before it starts: gives the request to start, or what to ask first. */
  runInterview: (request: RunInterviewRequest) => invoke<RunInterviewResult>("run_interview", { request }),
  start: (request: StartRequest) => invoke<string>("start_run", { request }),
  // control: true turns the mouse and keyboard on, false turns them off, null keeps
  // what the run had. What is left out of `changes` stays as it was.
  resume: (run: string, control: boolean | null, changes: ResumeChanges = {}) =>
    invoke<string>("resume_run", { request: { run, allow_control: control === true, no_allow_control: control === false, max_steps: changes.maxSteps, max_time: changes.maxTime, game_dir: changes.gameDir, workdir: changes.workdir } }),
  /** With `executor`, the message goes to that executor of the planner's run. `changes`
   *  are for a run that is not going and is continued with the message. */
  send: (id: string, text: string, executor?: number, changes: ResumeChanges = {}) =>
    invoke<SendResult>("send_message", { id, text, executor: executor ?? null, maxSteps: changes.maxSteps ?? null, maxTime: changes.maxTime ?? null, gameDir: changes.gameDir ?? null, workdir: changes.workdir ?? null }),
  imagePreview: (path: string) => invoke<string>("image_preview", { path }),
  /** Changes the executor model of a planner's run: now when it is going, else for its resume. */
  setExecutor: (id: string, model: string) => invoke<string>("set_executor", { id, model }),
  /** Names a run, or with an empty name lets it go by its goal again. Gives the name as kept. */
  renameRun: (id: string, title: string) => invoke<string | null>("rename_run", { id, title }),
  setPlanner: (id: string, model: string) => invoke<string>("set_planner", { id, model }),
  /** Stops the run, or with `executor` only that executor of it. */
  stop: (id: string, executor?: number) => invoke<string>("stop_run", { id, executor: executor ?? null }),
  /** Permanently deletes a stopped run and its run folder. Memory stays. */
  deleteRun: (id: string) => invoke<DeleteRunOut>("delete_run", { id }),
  /** Deletes every stopped run; live runs are skipped and reported back. */
  clearRuns: () => invoke<ClearRunsOut>("clear_runs"),
  compact: (id: string) => invoke<void>("compact_run", { id }),
  windows: () => invoke<{ windows: WindowInfo[] }>("list_windows"),
  history: (id: number) => invoke<History[]>("memory_history", { id }),
  addMemory: (text: string, kind: string, project?: string) => invoke<string>("memory_add", { text, kind, project }),
  memoryProjects: () => invoke<MemoryProject[]>("memory_projects"),
  memoryGames: () => invoke<GameSummary[]>("memory_games"),
  memoryGame: (id: string) => invoke<GameDetail>("memory_game", { id }),
  memoryGameUpdate: (id: string, patch: GamePatch) => invoke<GameDetail>("memory_game_update", { id, patch }),
  memoryGameMerge: (keep: string, other: string) => invoke<GameDetail>("memory_game_merge", { keep, other }),
  memoryFactUpdate: (source: string, id: number, op: "stale" | "refute") =>
    invoke<string>("memory_fact_update", { source, id, op }),
  /** The brief a run shows its model. Without a target it is the one a new run starts on. */
  memoryGameBrief: (id: string, run: { targetHash?: string; goal?: string; mode?: string } = {}) =>
    invoke<GameBrief>("memory_game_brief", { id, targetHash: run.targetHash || null, goal: run.goal || null, mode: run.mode || null }),
  /** The target facts and crashes `memory_search` gives a run, one line each. */
  memoryGameSearch: (id: string, query: string) =>
    invoke<string[]>("memory_game_search", { id, query, targetHash: null }),
  memoryPlaybook: (filters: PlaybookFilters) => invoke<Memory[]>("memory_playbook", { filters }),
  memoryUpdate: (id: number, op: MemoryOp) => invoke<string>("memory_update", { id, op }),
  memoryWipe: () => invoke<string>("memory_wipe"),
  memoryScope: (id: number, scope: string) => invoke<void>("memory_set_scope", { id, scope }),
  memoryEdit: (id: number, trigger: string, action: string) => invoke<void>("memory_edit", { id, trigger, action }),
  memoryMerge: (keep: number, other: number) => invoke<void>("memory_merge", { keep, other }),
  memoryCard: (projectId: string) => invoke<ProjectCard>("memory_card", { projectId }),
  memorySaveLayout: (projectId: string, sections: CardSection[]) => invoke<ProjectCard>("memory_save_layout", { projectId, sections }),
  memoryRescan: (projectId: string) => invoke<string>("memory_rescan", { projectId }),
  memoryRun: (id: string) => invoke<RunMemory>("memory_run", { id }),
  settings: () => invoke<Settings>("settings"),
  saveSettings: (raw: string) => invoke<Settings>("save_settings", { raw }),
  models: () => invoke<string[]>("model_suggestions"),
  defaults: () => invoke<Defaults>("get_defaults"),
  saveDefaults: (defaults: Defaults) => invoke<Defaults>("save_defaults", { defaults }),
  saveKey: (provider: string, key: string) => { catalogCache = null; return invoke<Settings>("save_key", { provider, key }); },
  removeKey: (provider: string) => { catalogCache = null; return invoke<Settings>("remove_key", { provider }); },
  testKey: (provider: string) => invoke<KeyTest>("test_key", { provider }),
  monitors: () => invoke<MonitorInfo[]>("list_monitors"),
  identifyMonitors: () => invoke<void>("identify_monitors"),
  openFolder: (path: string) => invoke<void>("open_folder", { path }),
  agentStatus: (endpoint?: string) => invoke<AgentStatus>("agent_status", { endpoint: endpoint ?? null }),
  agentCopy: (dest: string) => invoke<{ path: string; version: string; protocol?: number; sha256: string; bytes: number }>("agent_copy", { dest }),
  agentPairStart: (endpoint: string) => invoke<{ code: string; device_id: string; endpoint: string; agent_version: string }>("agent_pair_start", { endpoint }),
  agentPairConfirm: (endpoint: string) => invoke<{ paired: boolean; device_id: string; endpoint: string }>("agent_pair_confirm", { endpoint }),
  agentUnpair: (endpoint?: string) => invoke<{ unpaired: boolean }>("agent_unpair", { endpoint: endpoint ?? null }),
  readiness: () => invoke<ReadinessReport>("readiness"),
  claudeStatus: () => invoke<ClaudeSetup>("claude_status").then(noteClaude),
  /** Opens a terminal for `step`. `claudeStatus` tells how it goes. */
  claudeSetup: (step: ClaudeStep) => invoke<ClaudeSetup>("claude_setup", { step }).then(noteClaude),
  updateStatus: () => invoke<UpdateStatus>("update_status"),
  updateCheck: () => invoke<UpdateStatus>("update_check"),
  /** Starts the download. `updateStatus` tells how it goes. */
  updateDownload: () => invoke<UpdateStatus>("update_download"),
  updateCancel: () => invoke<UpdateStatus>("update_cancel"),
  /** Starts the downloaded installer. The app closes once that runs, so this only comes back when it does not. */
  updateInstall: () => invoke<void>("update_install"),
  /** Writes a ZIP of recent diagnostics, without anything private, to `path`. */
  exportDiagnostics: (path: string) => invoke<{ path: string; runs: number; events: number }>("export_diagnostics", { path }),
  runtimeDrivers: () => invoke<RuntimeDriverList>("runtime_drivers"),
  runtimeDriverSave: (driver: UserRuntimeDriver, replace = false) => invoke<RuntimeDriver>("runtime_driver_save", { driver, replace }),
  runtimeDriverDelete: (id: string) => invoke<void>("runtime_driver_delete", { id }),
  menuTemplates: () => invoke<MenuTemplateList>("menu_templates"),
  menuTemplateSave: (template: MenuTemplate) => invoke<MenuTemplate>("menu_template_save", { template }),
  /** Checks the saved file, so save edits first. */
  menuTemplateCheck: (id: string) => invoke<MenuCheck>("menu_template_check", { id }),
  menuTemplateDelete: (id: string) => invoke<void>("menu_template_delete", { id }),
  menuTemplateDuplicate: (id: string, name?: string) => invoke<MenuTemplate>("menu_template_duplicate", { id, name: name ?? null }),
  menuAiChat: (request: MenuAiRequest) => invoke<MenuAiResult>("menu_ai_chat", { request }),
};
