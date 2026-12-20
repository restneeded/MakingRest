// Typed wrappers for the commands in src/commands.rs.
import { invoke } from "@tauri-apps/api/core";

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
  memory: { start: number; step: number; stuck: number; compaction: number; pull: number; injections: number };
}
export interface RunSummary {
  id: string; goal: string; status: string; detail: string | null; model: string; workdir: string;
  project: string | null; started_ms: number; last_event_ms: number; steps: number; tool_calls: number;
  checks_total: number; checks_passed: number; resumable: boolean; live: boolean;
  max_steps: number | null;
  tokens: TokenStats;
  /** The executor model, when the run's model plans and hands the work to it. */
  executor: string | null;
  /** Tokens by role and model; more than one entry only when work was handed off. */
  roles: RoleTokens[];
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
}
export interface MemoryProject { id: string; name: string; paths: string[]; scanned_ms: number | null; records: number; }
export interface CardSection { section: string; quota: number; }
export interface ProjectCard {
  text: string; tokens: number; limit: number;
  rows: { id: number; tokens: number; pinned: boolean; note: string }[];
  layout: CardSection[]; unused: string[];
}
export interface MemoryReview {
  flagged: Memory[]; proposals: { record: Memory; text: string }[]; contradicted: Memory[]; misled: Memory[];
  changed_imports: { path: string; reason: string }[];
}
export interface RunMemory {
  phases: { phase: string; tokens: number; injections: number }[]; total_tokens: number;
  shown: { id: number; step: number; phase: string; tokens: number; kind: string; note: string; outcome: string }[];
  candidates: { step: number; signal: string; candidate: number | null; fate: string; record: number | null; note: string | null }[];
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
  goal?: string; goal_file?: string; model?: string; workdir: string; project?: string;
  verify: string[]; visual: string[]; windows: string[]; processes: string[]; full_screen: boolean;
  allow_control: boolean; judge_model?: string; max_steps?: number; max_time?: string; git_checkpoints: boolean;
  no_default_checks?: boolean; no_allow_control?: boolean; monitor?: string;
  goal_images?: string[];
  executor?: string; no_executor?: boolean;
  /** external, internal, or dma. */
  mode?: string;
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
  /** Runs get the reverse engineering tools. Off by default. */
  re_mode: boolean;
  /** Default cheat mode: external, internal, or dma. */
  workbench_mode: string;
}
export interface AgentStatus {
  paired: boolean; reachable: boolean;
  status?: string; endpoint?: string; device_id?: string;
  agent_version?: string; protocol?: number; stale?: boolean;
  failure?: { code: string; message: string; fix: string };
  fix?: string;
}
/** What `makingrest re status` reports about REA, the reverse engineering backend. */
export interface ReStatus {
  ready: boolean; install_dir: string; pinned: string; installed: string | null; update_available: boolean;
  node: string | null; node_version: string | null; node_ok: boolean; npm: string | null;
  ghidra: string | null; ida: string | null; hopper: string | null; kuna: string | null; engine: string | null;
  java_home: string | null; tools_dir: string; components: ReComponent[];
  problems: string[]; notes: string[];
}
export interface ReComponent {
  id: string; name: string; version: string; installed: string | null; needed: boolean; download_bytes: number; license: string;
}
export interface MonitorInfo {
  index: number; name: string; friendly_name: string; id: string;
  bounds: { x: number; y: number; width: number; height: number }; scale: number; primary: boolean;
}
export interface ModelEntry { id: string; name: string | null; note: string | null; }
export interface ProviderModels { provider: string; about: string; models: ModelEntry[]; error: string | null; note: string | null; }
export interface KeyTest { ok: boolean; message: string; }
export interface WindowInfo { id: number; title: string; process_name: string; minimized: boolean; foreground: boolean; }

// The live model catalog is asked for once per session. Refresh and any key change ask again.
let catalogCache: Promise<ProviderModels[]> | null = null;

export const api = {
  catalog: (refresh = false) => {
    if (refresh || !catalogCache) {
      catalogCache = invoke<ProviderModels[]>("list_models", { refresh }).catch((e) => { catalogCache = null; throw e; });
    }
    return catalogCache;
  },
  overview: () => invoke<Overview>("overview"),
  runs: () => invoke<RunSummary[]>("list_runs"),
  /** `tail` with `fromSeq` 0 reads only the newest that many events, from the end. */
  run: (id: string, fromSeq: number, tail?: number) => invoke<RunDetail>("run_detail", { id, fromSeq, tail: tail ?? null }),
  /** Resolves with the run's new stamp once something changes, or after about 15 seconds. */
  watch: (id: string, stamp: string) => invoke<string>("watch_run", { id, stamp }),
  draft: (id: string) => invoke<{ draft: DraftView | null; stamp: string }>("run_draft", { id }),
  /** One event's data with the whole of a tool result, for a call that was opened. */
  eventData: (id: string, seq: number) => invoke<any | null>("event_data", { id, seq }),
  /** A screenshot as a data URL, shrunk to at most `maxWidth` pixels wide. */
  screenshot: (id: string, name: string, maxWidth?: number) => invoke<string>("screenshot", { id, name, maxWidth }),
  start: (request: StartRequest) => invoke<string>("start_run", { request }),
  // control: true turns the mouse and keyboard on, false turns them off, null keeps
  // what the run had.
  resume: (run: string, control: boolean | null, maxSteps?: number) =>
    invoke<string>("resume_run", { request: { run, allow_control: control === true, no_allow_control: control === false, max_steps: maxSteps } }),
  /** With `executor`, the message goes to that executor of the planner's run. */
  send: (id: string, text: string, executor?: number) =>
    invoke<SendResult>("send_message", { id, text, executor: executor ?? null }),
  imagePreview: (path: string) => invoke<string>("image_preview", { path }),
  /** Changes the executor model of a planner's run: now when it is going, else for its resume. */
  setExecutor: (id: string, model: string) => invoke<string>("set_executor", { id, model }),
  setPlanner: (id: string, model: string) => invoke<string>("set_planner", { id, model }),
  /** Stops the run, or with `executor` only that executor of it. */
  stop: (id: string, executor?: number) => invoke<string>("stop_run", { id, executor: executor ?? null }),
  compact: (id: string) => invoke<void>("compact_run", { id }),
  windows: () => invoke<{ windows: WindowInfo[] }>("list_windows"),
  memory: (includeInactive: boolean) => invoke<Memory[]>("memory_list", { includeInactive }),
  history: (id: number) => invoke<History[]>("memory_history", { id }),
  addMemory: (text: string, kind: string, project?: string) => invoke<string>("memory_add", { text, kind, project }),
  memoryProjects: () => invoke<MemoryProject[]>("memory_projects"),
  memoryUpdate: (id: number, op: MemoryOp) => invoke<string>("memory_update", { id, op }),
  memoryWipe: () => invoke<string>("memory_wipe"),
  memoryScope: (id: number, scope: string) => invoke<void>("memory_set_scope", { id, scope }),
  memoryEdit: (id: number, trigger: string, action: string) => invoke<void>("memory_edit", { id, trigger, action }),
  memoryMerge: (keep: number, other: number) => invoke<void>("memory_merge", { keep, other }),
  memoryProposal: (id: number, accept: boolean) => invoke<void>("memory_proposal", { id, accept }),
  memoryCard: (projectId: string) => invoke<ProjectCard>("memory_card", { projectId }),
  memorySaveLayout: (projectId: string, sections: CardSection[]) => invoke<ProjectCard>("memory_save_layout", { projectId, sections }),
  memoryRescan: (projectId: string) => invoke<string>("memory_rescan", { projectId }),
  memoryReview: () => invoke<MemoryReview>("memory_review"),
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
  reStatus: () => invoke<ReStatus>("re_status"),
  reInstall: (reinstall: boolean) => invoke<ReStatus>("re_install", { reinstall }),
  agentStatus: (endpoint?: string) => invoke<AgentStatus>("agent_status", { endpoint: endpoint ?? null }),
  agentCopy: (dest: string) => invoke<{ path: string; version: string; protocol?: number; sha256: string; bytes: number }>("agent_copy", { dest }),
  agentPairStart: (endpoint: string) => invoke<{ code: string; device_id: string; endpoint: string; agent_version: string }>("agent_pair_start", { endpoint }),
  agentPairConfirm: (endpoint: string) => invoke<{ paired: boolean; device_id: string; endpoint: string }>("agent_pair_confirm", { endpoint }),
  agentUnpair: (endpoint?: string) => invoke<{ unpaired: boolean }>("agent_unpair", { endpoint: endpoint ?? null }),
};
