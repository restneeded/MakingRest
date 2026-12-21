# MakingRest 1.3.5 Plan — Built-in Analysis, Profile-Driven Tools, and Run Cleanup

Status: executed in 1.3.5. This replaces the 1.3.0 plan.

Baseline: `1.3.0` in worktree `makingrest1` (all 1.3 changes present, uncommitted). Paths below are relative to the repository root.

## Measurements that drive the payload work

Measured from the built 1.3.0 staged payload:

| Piece | Files | Size |
| --- | ---: | ---: |
| Whole staged payload | 18,814 | 1,902,315,101 B |
| `tools/rea` | 11,415 | 208,246,571 B |
| `tools/node` | 12 | 100,215,064 B |

REA and Node together are 11,427 files (61% of the payload file count), 308 MB on disk, and about 92 MB of downloaded archives (`rea-agents-7.1.0.tgz` 50.9 MB, `node-v26.15.0-win-x64.zip` 41.2 MB). The 1.3.0 installer is 567,346,295 bytes; a full installer build takes about 10 minutes, dominated by NSIS compression. Thousands of tiny `node_modules` files drive staging, tree hashing, and compression time.

## 0. Settled decisions

- **Remove REA and Node from the runtime and payload.** Node existed only to run `rea-agents/scripts/rea.mjs`. System Node/npm stays a build requirement for the Vite/TypeScript desktop UI (`npm ci`, `npm run build`, `tauri build`).
- **Build analysis directly in the harness** on bundled tools: Ghidra 12.2 + Temurin JDK for native decompilation/symbols/xrefs, capstone for assembly and instruction/byte search, dnSpyEx for .NET types/C#/IL, Detect It Easy for non-PE summaries, and the existing local PE/minidump/crash-log code.
- **Port the useful REA internals to Rust** (Phase 1): local PE inspectors, call-graph/path/feature tracing, and managed inspection over the dnSpy cache. REA is MIT licensed; add attribution in `NOTICE` for translated algorithms/parsers.
- **Analysis is always on.** Every run gets the analysis tools and analysis guidance. Remove the Settings toggle, `[re] enabled` control, `--re` / `--no-re`, the `makingrest re` subcommand, and all REA Settings/API/commands.
- **Tools follow the run choices.** A deterministic `ToolProfile` is resolved from cheat mode, game profile (engine, anti-cheat, preferred mode), target auto-detection, menu template, visual goal, and control setting. It selects the model-visible `re_*` tool subset, a profile-filtered `workbench` tool, the helper-command guide in the system prompt, and the New Run/Run page preview. Section 1 defines the exact contract.
- **Keep tool names `re_*`**; `re` means reverse engineering. Fixed set is 9 tools: `re_probe`, `re_inspect`, `re_search`, `re_decompile`, `re_trace`, `re_evidence`, `re_crash_analyze`, `re_crash_logs`, `re_crash_correlate`. Remove `re_discover_tools` and `re_call` (REA catalog bridge).
- **Keep memory schema v4 and `re_*` tables unchanged.** Existing targets, facts, crashes, evidence rows, and `ev_...` references stay readable. New findings use saved facts and `rs_...` spill handles. No migration, no data loss.
- **Keep `[re]` parseable for old configs.** `ghidra`, `max_output_bytes`, `decompile_timeout_secs`, `open_timeout_secs`, `call_timeout_secs`, and `log_dirs` remain active. `enabled`, `install_dir`, `node`, `ida`, `hopper`, `kuna`, and `server_side_families` become ignored legacy keys.
- **Run cleanup:** add Clear runs and per-run delete. They remove run folders, executor folders, and `goals.db` rows. `memory.db` and `binary.db` stay. Live runs are protected.
- **Version 1.3.5** across Cargo, UI, payload built rows, manifest, docs, and installer names.

## 1. How desktop choices select tools (the contract)

### 1.1 Inputs

| Source | Field | Profile effect |
| --- | --- | --- |
| New Run / `StartRequest.mode` / `--mode` | External, Internal, DMA | Memory access roots, CE bridge, build artifacts, launch/verify path, DMA/agent commands |
| New Run / `--game` / auto-detect | `GameProfile.engine`, `anti_cheat`, `preferred_mode` | Analysis engine, `.NET` vs native tools, dump recipes, mode suggestion, anti-cheat hint |
| New Run / `--menu-template` | pinned template or none | Overlay/menu capability and build guidance |
| Goal images, visual checks | `visual_goal` | Screen/OCR and numeric visual verification guidance |
| `allow_control` / desktop scope | control on/off | Desktop input capability notes; existing desktop tools stay gated by desktop scope |
| Target probe / session / dump | `WorkbenchSession.engine`, `anti_cheat`, `ReTarget.kind` | Recomputes and injects a profile update when engine/anti-cheat become known |
| `--no-workbench` / `[workbench] enabled=false` | no workbench | No profile prompt/tool guide; existing behavior |

`preferred_mode` and `anti_cheat` produce hints and a suggested mode in the UI. They never block a chosen mode or command.

### 1.2 `ToolProfile` contract

New module `crates/makingrest-wbcore/src/profile.rs`, exported from `lib.rs`.

```rust
pub const PROFILE_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    AnalysisNative,
    AnalysisDotnet,
    AnalysisCallGraph,
    AnalysisCrash,
    DumpEngine,
    StaticTools,
    MemoryLocal,       // process, CE, driver roots
    MemoryCeBridge,
    MemoryDma,
    AgentRemote,
    BuildExternal,
    BuildInternal,
    BuildDma,
    LaunchLocal,
    LaunchRemote,
    VerifyNumber,
    OverlayMenu,
    OverlayOptional,
    DesktopCapture,
    DesktopControl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKindHint { #[default] Unknown, NativePe, DotNet, UnityMono, UnityIl2Cpp, Unreal, Source }

pub struct ProfileInputs {
    pub mode: Mode,
    pub engine: Option<EngineFamily>,
    pub anti_cheat: Option<AntiCheatClass>,
    pub preferred_mode: Option<Mode>,
    pub target_kind: Option<TargetKindHint>,
    pub menu_template: bool,
    pub visual_goal: bool,
    pub allow_control: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolProfile {
    pub schema: u32,
    pub mode: Mode,
    pub engine: EngineFamily,
    pub anti_cheat: AntiCheatClass,
    pub target_kind: TargetKindHint,
    pub capabilities: BTreeSet<Capability>,
    pub re_tools: Vec<String>,
    pub helper_commands: Vec<String>,
    pub notes: Vec<String>,
}

pub fn resolve(inputs: &ProfileInputs) -> ToolProfile;
pub fn view(profile: &ToolProfile) -> ProfileView;       // UI groups, chips, hints
pub fn prompt_block(profile: &ToolProfile) -> String;    // mode + engine + helper guidance
```

`ProfileView` is a serialized UI shape: `{ mode, engine, anti_cheat, target_kind, tool_count, groups: [{id, title, items: [{id, label, detail}]}], hints: [String] }`. Labels live in Rust so the desktop app never duplicates capability rules. `resolve` is pure and tested directly.

### 1.3 Capability matrix

**Cheat mode (from New Run / `--mode`):**

| Capability | External | Internal | DMA |
| --- | --- | --- | --- |
| Memory roots | `mem --root auto|process|ce|driver` | same local roots | `mem --root dma --dma-root <MemProcFS>` |
| CE bridge | `ce status|start|script|stop`, `mem trace-writer` | same | omitted from guide and `workbench` allowlist |
| DMA/agent | omitted | omitted | `dma probe`, `agent status|probe|pair|copy|approve|unpair` |
| Build | `build` -> EXE | `build` -> DLL + loader | `build` -> DMA EXE |
| Launch | `launch --spec` local | `launch --spec` starts loader | `launch --spec --remote` |
| Verify | `verify number` local | local | `verify number --remote` (capture/HID fallback note) |
| Overlay | separate click-through window | owned by DLL/loader | separate DMA window / remote |
| `re_*` tools | full per-engine set | full per-engine set | full per-engine set |

**Game engine / target kind:**

| Engine / kind | `analysis.*` capabilities | `re_*` tools | Engine-specific helper guide |
| --- | --- | --- | --- |
| Unknown (start) | native + callgraph + crash (superset) | 9 (includes `re_trace`) | `target probe`, `session init`, `dump` after engine is found |
| Native PE / Source | native + callgraph + crash | 9 | `re_probe`/`re_inspect` PE views, `re_trace`, `static`, `dump import` |
| `.NET` | dotnet + crash | 8 (`re_trace` omitted) | `re_inspect view:"types"|"native"`, `re_decompile` C#/IL via dnSpyEx, `dump import --engine dotnet` optional |
| Unity Mono | dotnet + native host + crash | 8 | Inspect `Assembly-CSharp.dll` through dnSpyEx (`types`/`native`/C#), `dump import --engine unity_mono`, `re_probe` Unity note |
| Unity IL2CPP | native + callgraph + crash | 9 | `re_probe` on `GameAssembly.dll`, `dump run ... --engine unity_il2cpp` (Zircon) or Il2CppDumper output `dump import --engine unity_il2cpp` |
| Unreal | native + callgraph + crash | 9 | `re_probe`/`re_trace`, `dump run ... --engine unreal` (Zircon) or Dumper-7/UE4SS output `dump import --engine unreal` |

All engines keep `re_probe`, `re_inspect`, `re_search`, `re_decompile`, `re_evidence`, and the three `re_crash_*` tools. `re_inspect`/`re_decompile` spec descriptions advertise the engine-relevant views (PE views + `types`/`native` for `.NET`; Ghidra C + capstone assembly vs dnSpy C#/IL). `re_trace` is exposed only when `AnalysisCallGraph` is present. Unknown starts with the superset so auto-detection can use any tool; a later profile note narrows guidance without changing the already-started tool list.

**Menu, visual goal, and control:**

| Choice | Profile addition |
| --- | --- |
| Menu template pinned | `OverlayMenu`; pinned `menu.json` guidance; `build` uses the template automatically |
| No menu template | `OverlayOptional`; no pinned template line; `overlay = true` remains available in `cheat.toml` |
| Visual goal images or visual checks | `DesktopCapture`, `VerifyNumber` guidance (screen/OCR/numeric verify) |
| Control allowed | `DesktopControl` guidance (click, type, key, batch) |
| Zero effect on profile | Model/executor choice, step/time limit, monitor, extra checks, goal file, research/git flags |

**Anti-cheat and preferred mode:**

| Game value | Effect |
| --- | --- |
| `preferred_mode = dma/internal/external` | Profile carries `suggested_mode`; New Run shows a "Use <mode>" link; no automatic overwrite after the person touches mode |
| `anti_cheat = kernel` | Hint: prefer driver/CE short-lived or DMA reads |
| `anti_cheat = dma_aware` | Hint: DMA mode recommended |
| `anti_cheat = user_mode` | Hint: process/CE reads acceptable |
| `none` / `unknown` | Generic guidance |

Tools that never vary: `shell`, `read_file`, `write_file`, `edit_file`, `finish`, `memory_note`, `memory_search` (plus existing conditional research/git/desktop tools). The `workbench` tool and prompt guide are what expose mode/engine-specific helper usage; `shell` remains available for scripts, quoting, and raw helper fallback.

### 1.4 Model-facing behavior

- **`re_*` tool specs:** `makingrest_re::specs_for(&ToolProfile)` (and `Toolbox::with_re_profile`) filters `re_trace` by `AnalysisCallGraph` and adjusts `re_inspect`/`re_decompile` descriptions and view enums. `ReToolkit` dispatch still accepts all views so resumed/updated runs never fail a valid call.
- **New `workbench` tool:** `crates/makingrest-tools/src/workbench.rs` exposes one profile-aware helper runner:
  - Spec name `workbench`; parameters `{ "command": string }` (for example `mem scan --type u32 --value 100 --root process`). It parses quoted arguments and invokes the bundled `makingrest-wb.exe` directly.
  - Description is generated from `ToolProfile`: compact list of allowed command families and the mode/engine recipes. `ToolProfile.helper_commands` is the allowlist; a command outside the profile returns a short error naming the profile and allowed alternative.
  - `ToolContext` gains `workbench: Option<WorkbenchToolContext>` containing helper path, state/workbench dirs, mode, and profile; CLI fills it after `prepare_workbench_env`. Tests inject a fake helper path. Output is capped with the same cap/cancel/timeout rules as `shell`; failures return exit code, stdout, and stderr tail.
  - `shell` keeps `$env:MAKINGREST_WB` and works as fallback. Docs and prompt prefer `workbench` for helper commands and `shell` for files/scripts. `re_profile` and docs are updated together.
- **System prompt:** `makingrest_wbcore::prompt::prompt(settings)` uses `settings.profile` when present and falls back to resolving from `mode`, `menu_template`, and unknown engine for old runs. It emits: fixed workbench lines, mode recipe, engine recipe, menu-template line (only when pinned), visual/control lines when applicable, and a compact helper command list. It stays byte-stable within a run and under 3,200 chars (tested). `re_profile.rs` is always appended and rewritten around direct analysis (`re_probe`, local views, `re_decompile`, `re_trace`, crashes, `re_evidence`, `rs_...`), under 450 tokens.
- **Profile persistence:** `WorkbenchSettings` gains `#[serde(default, skip_serializing_if = "Option::is_none")] pub profile: Option<ToolProfile>`. `SupervisorSettings` drops `re`. The stored settings JSON in `goals.db` carries the profile for resume.
- **Dynamic auto-detect updates:** in `Supervisor::update_active_target` and around `maybe_inject_game_brief`, refresh inputs from the game profile, `WorkbenchSession.engine`/`anti_cheat`, and `ReTarget.kind` (`dotnet` -> `DotNet`; game profile engine wins). If the resolved profile changes (capabilities/engine/anti-cheat/target kind), store `RunState.tool_profile`, build a short deterministic profile note (<= 160 tokens), push it to `pending_notes`, log `InjectionPhase::Profile` (new enum value `"profile"`), emit a `Memory` event with `action: "profile"`, `phase: "profile"`, and the profile fields, and keep it across compaction via `CarryInput.profile` / `carry_block` (`Tool profile: ...`). The system message is not rewritten mid-run, preserving prompt cache.
- **Run events:** `run_started` adds `"profile": {mode, engine, anti_cheat, target_kind, capabilities, re_tools, helper_commands}`. `RunSummary` exposes the profile view from that event or stored settings. `MemoryTokens` gains `profile`; usage parsing folds `"profile"`, `InjectionPhase::ALL` gains `Profile`, and `RunMemoryOut`/`memory.ts` show the phase as "Tool profile".
- **Executors:** fix `ExecutorLaunch` and `launch.rs` to carry workbench state. `ExecutorLaunch` gains `workbench_mode`, `game_id`, `menu_template`, and `profile`. `launch.rs` passes `--mode`, `--game`, `--menu-template`, and a hidden `--workbench-profile <json>` flag to the executor `run`; `cmd_run` accepts the hidden flag and uses that profile directly. This removes the current omission where executor runs fall back to External mode.

### 1.5 Desktop UI surfaces

- **New Run:** a **Tools for this run** card below the cheat-mode/game/menu row. It renders `ProfileView` groups as chips and hints: Analysis, Memory, Build/Verify, Extras. Refresh it whenever mode, game, menu template, visual goal images, or control changes (sequence-guarded, no stale render). The Game hint shows engine, anti-cheat, facts/open crashes, and preferred mode; when `suggested_mode` differs from the current mode, show `Use <mode>` to apply it. No new dropdown is added; mode, game, template, visual goal, and control already express what is being made.
- **Memory / Game profile:** the existing Edit profile form gets `datalist` suggestions for engine (`native`, `dotnet`, `unity_mono`, `unity_il2cpp`, `unreal`, `source`) and anti-cheat (`none`, `user_mode`, `kernel`, `dma_aware`, `unknown`), preserving custom text. The game detail and edit box show the profile-derived tools for the game's preferred mode (or External when unset) using the same `tool_profile` preview command.
- **Run:** header gains a Tools/Profile line built from `RunSummary.profile` (for example `External · Unity IL2CPP · 9 tools · CE bridge`) with a title listing groups/commands. Profile update events render as a compact note in the timeline. `runMemoryCard` adds the Tool profile phase label.
- **Settings / system check:** delete the Reverse engineering section, REA card, `re_mode` default, REA API wrappers/commands, and `reCard`. `readiness.rs` replaces `"rea"` with `"analysis"` / **Binary analysis (Ghidra)** (required), resolving bundled `ghidra` and `jdk` (and reporting `dnspyex`/`x64dbg`/`detect-it-easy` availability) without a CLI subprocess or install action. `readiness.ts` drops the install branch and `installing` state. Onboarding text changes "install or refresh it" to "shows a fix when something is missing".

### 1.6 The 9 analysis tools

These are the `re_*` implementations in `crates/makingrest-re/src/router.rs` (with helpers in `analysis.rs`, `dotnet.rs`, `probe.rs`):

| Tool | Direct behavior |
| --- | --- |
| `re_probe` | Local target probe, SHA-256, PE summary, known facts. `backends` reports `{ghidra, jdk, dnspy, x64dbg, die}`; `next` hints name `re_inspect`, `re_search`, `re_decompile`, `re_trace`, crash tools, and `re_evidence`. No REA/Node fields. |
| `re_inspect` | Native PE views: `summary` (timestamp, image base, entry RVA, subsystem, `.NET` flag, overlay size, resource-directory presence, DIE packer/compiler summary), `sections`, `imports` (standard + delay-load), `exports` (named, ordinal, forwarded), `strings`, `load_config` (TLS callbacks, CFG flags/table, security cookie, SafeSEH), `resources` (type/name/language and RVA/size entries; no icon decode), `entropy` (file and per-section Shannon entropy plus high/low runs). `.NET` adds `types` (types, member signatures, enums, constants) and `native` (P/Invoke/native boundaries) from the dnSpy cache. Other formats return local probe notes plus DIE summary. `"rea"` view removed. |
| `re_search` | `strings` local. `symbols` from PE exports/imports, Ghidra labels, and .NET type/method names. `procedures` from the Ghidra function index or .NET cache. `instructions` from capstone disassembly text matching. `bytes` parses IDA-style patterns such as `48 8B ?? 05` and scans executable sections for RVA/VA hits. |
| `re_decompile` | Accept `address` as VA or RVA, or resolve `function` by export, Ghidra index, or .NET name. Views: `pseudocode` (Ghidra C or dnSpy C#), `assembly` (capstone using Ghidra bounds; dnSpy IL for .NET), `callers` (Ghidra xrefs with local PE call-xref fallback), `callees` (Ghidra called functions with capstone call-target fallback). Model-shaped JSON without `via`; errors suggest `re_search`/`re_inspect`. |
| `re_trace` | Navigation over the cached function index and xrefs. `call_graph`: start symbol/address, direction callers/callees, depth, limit; returns canonical RVA/name nodes and edges, marking unresolved indirect calls. `path`: start and goal; returns shortest observed call path and marks missing discovery unknown. `feature`: literal query over function names, exports, and local strings; returns matched addresses and referencing addresses from one batched Ghidra xref run plus local fallback. Reimplemented from REA `get_call_graph`, `trace_call_path`, `trace_feature`, `find_xrefs_to_name`. |
| `re_evidence` | Read spill handles (`rs_...`) by page/grep; list findings for a path; record findings for a path. Drop the `evidence_id` REA fetch (resolve cached handles as legacy convenience only). Old evidence rows stay readable. |
| `re_crash_analyze` | Unchanged local minidump reader and signature recording; update `next` text. |
| `re_crash_logs` | Unchanged local Event Log / WER / dump / log search. |
| `re_crash_correlate` | Same site mapping, stack frames, PE annotations, and saved knowledge. Replace `via_rea` site decompiles with direct Ghidra/dnSpy: `site.pseudocode`, `site.assembly` with `around_fault`, `site.callers` for the fault frame. Update `unknowns`/`next` to name Ghidra/dnSpy failures and saved facts instead of `ev_...` ids. |

`TOOL_NAMES` is `[&str; 9]`; `specs()` returns the full set for tests and `specs_for(profile)` applies section 1.3.

## 2. Phases

Each phase ends with `cargo fmt --all --check`, relevant tests, and a working tree that compiles. Do not start a later phase on a broken earlier one.

### Phase 0 — Profile contracts and compatibility foundations

Files:

- New `crates/makingrest-wbcore/src/profile.rs`; export `pub mod profile` and re-exports in `crates/makingrest-wbcore/src/lib.rs`.
- `crates/makingrest-wbcore/src/workbench.rs`: add `profile: Option<ToolProfile>` with serde default/skip; keep `PartialEq, Eq` compatibility.
- Tests in `profile.rs` and `workbench.rs`.

Work:

1. Implement `Capability`, `TargetKindHint`, `ProfileInputs`, `ToolProfile`, `ProfileView`, `ProfileGroup`, `ProfileItem`, `resolve`, `view`, `prompt_block`.
2. Implement mapping from `EngineFamily::parse`, `AntiCheatClass::parse`, and string target kinds (`pe`, `dotnet`, `unity_il2cpp`, `unity_mono`, `unreal`, `source`).
3. Add matrix tests: all three modes; unknown/native/dotnet/unity mono/IL2CPP/unreal/source; menu on/off; visual/control; preferred-mode suggestion; anti-cheat hints; `re_tools` counts 8 vs 9; command allowlists (`dma`/`agent` only for DMA, `ce` absent for DMA); prompt block has no `REA`, mentions relevant commands, and stays within size.
4. Verify old `WorkbenchSettings` JSON without `profile` deserializes to `None` and `prompt` falls back cleanly.

Acceptance: `cargo test -p makingrest-wbcore` green; no behavior change in runs yet.

### Phase 1 — Direct analysis engine, Ghidra cache, and REA ports

Files:

- `crates/makingrest-static/src/ghidra.rs`, `src/lib.rs`; new `payload/ghidra_scripts/makingrest/ExportFunctions.java`; edit `ExportFunction.java`, `ExportXrefs.java`.
- `crates/makingrest-re/src/{lib.rs, router.rs, probe.rs, backends.rs, analysis.rs (new), dotnet.rs (new)}`; delete `mcp.rs`, `catalog.rs`, `mock.rs`, `setup.rs`, `components.rs`; remove `tests/mock_process.rs`, `tests/live_rea.rs`.
- `crates/makingrest-re/Cargo.toml`: add `makingrest-static.workspace = true`; drop mock test target.
- `crates/makingrest-re/tests/re_eval.rs`, `evals/re-toolpack/expect.json`, `evals/re-toolpack/README.md`.
- `crates/makingrest-tools/src/re.rs` (profile-aware `with_re_profile`).

Work:

1. **Ghidra cache:** add `GHIDRA_CACHE_VERSION = 2`, persistent per-SHA project under `<cache>/ghidra-v2/<sha>/`, atomic directory lock, metadata file with imported program name and version, `-process <program> -noanalysis` reuse, per-function JSON cache, typed failures. `run_decompile` and `makingrest-wb static decompile` keep working through the new path.
2. **Scripts:** `ExportFunctions.java` writes `{cache_version: 2, functions: [{name, entry_rva, end_rva, signature, calls: [rva]}]}` sorted by entry RVA (cap 50,000). `ExportFunction.java` decompiles only the requested/containing function and exports name, entry/end RVA, pseudocode, named+RVA callees/callers, xrefs; preserve existing parse fields. `ExportXrefs.java` accepts comma-separated target RVAs and writes one combined result.
3. **Direct engine:** delete REA transport/install modules. Add `AnalysisTools` resolving `ghidra`, `jdk`, `dnspyex`, `x64dbg`, `detect-it-easy` from `Payload` with `[re] ghidra` override. Add injectable `Analysis` trait/engine with:
   - `GhidraAnalysis`: index, decompile, callers/callees, batch xrefs, capstone assembly, call graph/path/feature queries.
   - `DotnetAnalysis`: run bundled `dnSpy.Console.exe <binary> -o <cache>/dotnet-v1/<sha> --no-resources --no-baml --no-sln --spaces 4` once under lock; parse cached C# for types, member signatures, enum values, constants, P/Invoke/native boundaries; `-t <type>`/`-l IL` for IL/type output. Pin exact flags in one tested helper (verified `--help` supports `-o`, `-t`, `-l`, `--no-sln`, `--no-baml`, `--no-resources`, `--spaces`).
   - `LocalAnalysis`: extend `probe::Pe` with delayed imports, ordinal/forwarded exports, PE load config (TLS callbacks, CFG flags/table, security cookie, SafeSEH), resource tree summary (type/name/language, RVA/size/digest; no icon decode), byte entropy/high-low runs; DIE summary for non-PE; capstone instruction search; AOB/byte scan; VA/RVA resolution.
4. **Slim config/stats:** `ReConfig` gets `cache_dir`, keeps caps/timeouts/log dirs and Ghidra override; remove `install_dir`, `server`, `server_side_families`; rename `ReStats` fields to direct counters (`analysis_runs`, `cache_hits`, `spilled`, `bytes_kept_out`) and update eval/debrief consumers.
5. **Tool routing:** remove REA plumbing (`via_rea`, `pick`, `ensure_catalog`, `ensure_open`, `raw_call`, `call_tool`, `lookup_address`, `index_evidence`, `lean_evidence`, `call_arguments`, `result_payload`, `error_text`, `find_key`); remove new `ev_...` creation but keep reading old `ev_...` rows/handles. Implement the 9 tools in section 1.6: PE views, `.NET` views, local `re_search` kinds, direct `re_decompile`, `re_trace` call_graph/path/feature, direct crash correlation, updated `next`/`unknowns` text. `re_inspect` view `"rea"` removed; `TOOL_NAMES` is `[&str; 9]`; `specs()` remains full for tests and `specs_for(profile)` filters.
6. **Profile-aware re specs:** `ReToolkit::specs_for`/`makingrest_re::specs_for(profile)` returns only allowed `re_*` tools and tailored `re_inspect`/`re_decompile` descriptions/views; `Toolbox::with_re` stays for tests, `Toolbox::with_re_profile` is used by runs.
7. **Tests/eval:** rewrite `re_eval.rs` and `expect.json` around fake `Analysis`; port router tests to fake engine; add tests for PE views, trace modes, .NET parsing, AOB search, VA/RVA resolution, profile-filtered specs, errors; add one ignored live Ghidra test for cache reuse/index/call edges/decompile.

Acceptance: fake-engine tests pass; live smoke against `evals/re-toolpack/bin/game.dll` creates cache and serves a second call from disk; new PE/trace/.NET tests pass.

### Phase 2 — Always-on harness, profile-driven tools, prompt, CLI, and executors

Files:

- `crates/makingrest-tools/Cargo.toml`, `src/lib.rs`, `src/re.rs`, new `src/workbench.rs`; `crates/makingrest-core/src/re_profile.rs`, `supervisor.rs`, `parallel.rs`, `memory_glue.rs`, `usage.rs`, `eventlog.rs`, `crates/makingrest-memory/src/lib.rs` (InjectionPhase only).
- `crates/makingrest-cli/Cargo.toml`, `src/main.rs`, `src/launch.rs`; replace `src/re_cmd.rs` with `src/re_tools.rs`.
- `crates/makingrest-app/Cargo.toml` (remove `re` feature if not already); workspace `Cargo.lock`.
- `crates/makingrest-models/src/config.rs` (document legacy `[re]` keys).
- Core/CLI tests (`tests/memory_*.rs`, supervisor tests, launch tests).

Work:

1. Make `makingrest-re` an unconditional dependency of `makingrest-tools`; remove `re` features from tools/app/CLI and `#[cfg(feature = "re")]` branches; remove `Command::Re`, `RunArgs`/`ResumeArgs` `re`/`no_re`, `re_cmd::wanted`.
2. Add `re_tools.rs`: build `ReToolkit` with `cache_dir = state_dir.join("cache")`, build profile-aware `Toolbox` with `with_re_profile`, and add `WorkbenchTool` when workbench is enabled.
3. Implement `workbench` tool and `ToolContext.workbench` / `Toolbox::with_workbench`; quote-aware argument split; profile allowlist; direct helper spawn with env (`MAKINGREST_HOME`, `MAKINGREST_WORKBENCH_DIR`, `MAKINGREST_WORKDIR`, `MAKINGREST_MODE`, `MAKINGREST_ROOT`); timeout/cancel/output cap; tests with fake helper.
4. `cmd_run`: resolve game before profile; compute `ProfileInputs` from mode, game profile engine/anti-cheat/preferred mode, menu template, visual/desktop settings; set `WorkbenchSettings.profile`; call `prepare_workbench_env`; build profile-driven toolbox; pass profile in `SupervisorSettings.workbench`. Hidden `--workbench-profile` arg accepted for executor runs and skips recomputation.
5. `cmd_resume`: after applying `--mode`/`--menu-template`/`--game` and loading `settings.workbench`, recompute profile when any workbench input changed or stored profile is missing; rebuild tools from it; keep stored profile otherwise.
6. Rewrite `workbench::prompt` to use profile with fallback; always append `re_profile::prompt`; remove `SupervisorSettings.re` and `run_started` `"re"` field. Add `run_started.profile` compact object; store `RunState.tool_profile`/`tool_profile_key`/`profile_note`; add `InjectionPhase::Profile`, `MemoryTokens.profile`, carry support (`CarryInput.profile`, `carry_block` "Tool profile:"), usage parsing/`UsageFold`, memory event logging.
7. Extend `update_active_target` (and post-tool call site) to refresh profile from game profile/session/target kind and inject a profile update note when changed; tests for dotnet/Unity auto-detect, profile note cap, carry across compaction, and no rewrite of system message.
8. Executors: add `workbench_mode`, `game_id`, `menu_template`, `profile` to `ExecutorLaunch`; populate in `supervisor.rs`; pass `--mode`, `--game`, `--menu-template`, `--workbench-profile <json>` in `launch.rs`; update launch test and executor fake run.
9. Update all supervisor/CLI test settings literals: remove `re`, add `profile` where needed; assert native tool list has 9, `.NET` list has 8; assert prompt differs by mode/engine/menu/visual and includes `workbench` tool guidance without `REA`; fake-model test calls `workbench mode show` or `target probe`.

Acceptance: `cargo test --workspace` (or relevant crates) green; CLI run fake model sees profile-driven specs/commands; `--no-workbench` unchanged.

### Phase 3 — Desktop app integration and system check

Files:

- `crates/makingrest-app/src/commands.rs`, `backend.rs`, `readiness.rs`, `memory_view.rs`; `ui/src/api.ts`, `views/new-run.ts`, `views/run.ts`, `views/memory.ts`, `views/settings.ts`, `views/readiness.ts`, `views/onboarding.ts`, `ui/src/style.css`.
- App tests (`backend.rs`, `readiness.rs`, `memory_view.rs`) and browser verification script (mocked Tauri, temporary, removed after).

Backend/API work:

1. Add Tauri command `tool_profile(ToolProfileRequest { mode, game_id, menu_template, visual_goal, allow_control }) -> ProfilePreviewOut { view: ProfileView, suggested_mode: Option<String> }`; read game profile from `memory.db` when `game_id` is set, otherwise unknown engine. Register in `generate_handler!`; add `api.toolProfile` + TS interfaces (`ToolProfile`, `ProfileView`, `ProfileGroup`, `ProfileItem`, `ProfilePreview`).
2. Extend `RunSummary` with `profile: Option<ProfileView>` parsed from `run_started.profile` (fallback: stored `WorkbenchSettings.profile` in `record.settings`); include profile in `RunDetail`/memory run output. Update TS `RunSummary`/`RunMemory` (`phases` already strings; add profile fields). Add profile update event to `RunDetail` events (already raw events) and `runMemory` phase parsing.
3. Remove `re_status`/`re_install` commands and `RE_INSTALLING`; remove `api.reStatus`/`reInstall`/`ReStatus`; remove `Defaults.re_mode` from `defaults.rs`/API/settings.
4. System check: rename `ProbeRunner::reverse_engineering` to `analysis`; resolve bundled payload `ghidra` and `jdk`, report ready versions and other bundled analysis tools; title `Binary analysis (Ghidra)`, required, action `recheck` only, no CLI spawn/install action; update tests (9 items, `analysis` present, no `rea`, missing payload case).
5. `api.ts`/`Defaults` cleanup; register `memory`/run profile fields; update `RunSummary` tests.

UI work:

1. New Run: load games + defaults; compute and render `ProfileView` in a new `profileBox` below `cheatBox`; refresh on mode/game/template/menu change, goal image add/remove, visual check/allow-control changes; use sequence guard; show engine/anti-cheat/current version/preferred mode in game hint and a `Use <mode>` link when preferred differs. Keep draft persistence/localStorage behavior and existing StartRequest fields.
2. Memory: `openEdit` gets datalists for engine/anti-cheat suggestions and a read-only "Tools for this game" preview using `api.toolProfile` (preferred mode or current mode) with loading/error fallback; game list/detail remain compatible; New Run picks the edited values on the next visit.
3. Run: header adds a profile/tools line; include profile in `headKey` for redraw; show profile update events (`memory`/profile) as a small timeline note; `runMemoryCard`/phase labels add "Tool profile"; `contextCard` unchanged.
4. Settings: remove section VII Reverse engineering and `reCard`; renumber Game workbench to VII; `defaults.ts` no longer writes `re_mode`/`[re] enabled`; keep existing `[re]` keys untouched. `readiness.ts` remove install branch/`installing`; onboarding text update.
5. Styles: `.profile-preview`, `.profile-group`, `.profile-chip`, `.profile-hint`, `.run-tools`, responsive stacking in `style.css`; ensure table/run header layouts do not overflow at narrow widths.
6. Browser verification: mock Tauri handlers for `tool_profile`, `memory_games`, `start`, `list_runs`, `run`, `memory_run`, settings/readiness; exercise New Run with external/internal/dma × native/unity_il2cpp/dotnet games × menu on/off and verify chips/suggested mode; Start sends original request; Run header shows profile and profile update event; Settings has no REA/reverse section; system check shows analysis; Memory edit datalists/preview work; test desktop and narrow viewports; no console errors.

Acceptance: UI tests (`npm test`, `npm run build`) and browser checks pass; no `re_mode`/REA UI remains.

### Phase 4 — Payload cleanup, build scripts, and docs

Files: `payload/pins.toml`, `scripts/build-payload.ps1`, `NOTICE`, `README.md`, `docs/bundle.md`, `docs/usage.md`, `docs/cheat-memory.md`, `docs/providers.md`, `docs/design/speed.md`, `evals/re-toolpack/README.md`, `crates/makingrest-app/ui/src/views/onboarding.ts`.

Work:

1. Delete `[entries.rea]` and `[entries.node]` from `payload/pins.toml`; delete the `if ($id -eq 'rea')` npm branch from `build-payload.ps1`; clear `$Stage` before staging (`if (Test-Path $Stage) { Remove-Item -Recurse -Force $Stage }`) so stale `tools\rea`/`tools\node` cannot enter a reused stage.
2. Remove REA/Node rows and language in `NOTICE`, `README.md`, `docs/bundle.md`; mark `[re]` legacy fields in `docs/usage.md`; update `docs/usage.md` for direct tools, profile-driven `workbench` tool, New Run tools preview, Run profile header, Runs cleanup, Settings/system check; update `docs/cheat-memory.md` REA wording; update `docs/providers.md` mention; update eval README.
3. Document payload/package license attribution for translated REA algorithms (MIT) in `NOTICE`.

Acceptance: staged payload contains no `tools/rea`/`tools/node`; docs and UI copy have no stale `REA`/`--re`/`makingrest re` claims; `payload verify` passes on the stage.

### Phase 5 — Clear runs and per-run delete

Files: `crates/makingrest-goal/src/store.rs`, `crates/makingrest-app/src/backend.rs`, `commands.rs`, `ui/src/api.ts`, `ui/src/views/runs.ts`, `views/run.ts`, `style.css`, tests.

Work:

1. `TaskStore::delete_run(run_id) -> Result<bool, StoreError>` deletes `tasks`, `claims`, `checkpoints`, `runs` in one transaction; `delete_runs(ids)` for batches; `run_ids()` for orphan cleanup.
2. Backend helpers: `executor_run_ids(state_dir, planner_id)`, `delete_run(state_dir, id, is_live)`, `clear_runs(state_dir, is_live_fn)` returning `DeleteRunOut { removed }` / `ClearRunsOut { removed, running }`. Refuse live planner/executor runs (`Stop the run first`); remove run dir(s), executor dirs, task rows for removed ids; evict `FACTS` cache entries; folder removal errors propagate without deleting that run's DB row.
3. Tauri `delete_run` / `clear_runs` commands registered; clear computes live ids from `AppState::live` before calling backend; delete drops ended launched entry.
4. API `deleteRun`/`clearRuns`; Runs page header **Clear runs** with confirm and result toast/reload/side refresh; row **Delete** stops click propagation, disabled for live, confirm names goal, removes or reloads list; Run header **Delete** confirms then navigates to Runs; styles and narrow layout check.
5. Tests: TaskStore delete isolation; backend deletes executor dirs/rows/cache and leaves memory DB/records; live protection; clear skips live; missing/invalid id errors; UI browser checks for confirm/cancel/empty state/click isolation.

Acceptance: runs page cleanup works end to end; `memory.db` and `binary.db` remain intact; live run protected.

### Phase 6 — Version 1.3.5, final verification, and installer

Files: root `Cargo.toml`, `Cargo.lock`, `ui/package.json`, `ui/package-lock.json`, `payload/pins.toml` built versions, `scripts/build-payload.ps1` default version, version strings in tests (`manifest.rs`, payload, bindb, dump, remote, workbench CLI, app backend crash tests), `docs/bundle.md` payload version, `README.md` 1.3.5 paragraph, `docs/plan.md` status.

Work:

1. Bump to `1.3.5`; built payload rows `1.3.5`; payload manifest `1.3.5+payload.1`.
2. Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked --offline -- -D warnings`, `cargo test --workspace --locked --offline`; UI `npm test`, `npm run build`.
3. Staged payload check: no `tools/rea`/`tools/node`; measure file count/bytes against 1.3.0 baseline; build installer with `scripts\build-installer.ps1`; record elapsed time vs ~599 s baseline, installer sizes vs 567,346,295 B, SHA-256 hashes.
4. Smoke: `makingrest --version` / `makingrest-wb --version` = `1.3.5`; payload manifest version; `makingrest-wb static decompile` with cache reuse; scripted fake-model run exercising profile-driven `re_probe`/`re_decompile`/`workbench` `target probe`/`mem`; direct tool smoke for PE views, `re_trace`, .NET dnSpy cache, crash correlate; browser final pass.
5. Report paths of installers `MakingRest_1.3.5_x64-setup.exe` and `MakingRest_DMA_Helper_1.3.5_x64-setup.exe`; leave all changes uncommitted unless asked.

## 3. Verification matrix

| Area | Checks |
| --- | --- |
| Profile resolver | Unit matrix all modes × engines × menu/visual/control; 8 vs 9 re tools; allowlists; prompt no REA; stable bytes |
| Ghidra/direct engine | Fake engine tests; ignored live Ghidra cache/index/xref test; PE view tests; dnSpy helper test; trace call_graph/path/feature; crash correlate |
| Harness | Fake-model run sees profile tools/prompt; `workbench` tool success/reject/quote/timeout; dynamic profile update injection + compaction carry; resume recompute; executor propagation |
| Desktop | Browser: New Run preview updates/suggested mode/start; Run header/profile event/memory phase; Memory game edit datalists/preview; Settings no REA; readiness analysis check; Runs clear/delete; narrow viewport; mocked Tauri console clean |
| Runs cleanup | Unit/backend tests for delete/clear/live/executor/cache/memory untouched; confirm/cancel/click isolation |
| Payload/installer | No rea/node stage; counts/bytes; payload verify; version 1.3.5; installer time/size/hashes; CLI/harness smoke |

## 4. Risks and limits

- Ghidra project reuse flags (`-process`, `-noanalysis`, import metadata) must be verified against bundled Ghidra 12.2 in Phase 1. Corrupt cache falls back to one locked re-import. Cache per binary can reach hundreds of MB under `<state_dir>/cache`.
- dnSpyEx console behavior is pinned by one helper and tested against a fixture; a missing dnSpy yields a clear reinstall message and fallback guidance.
- Auto-detected engine changes update guidance via a separate injection so the system prompt stays cache-stable. Tools already registered at start remain callable; only guidance narrows. Known-engine starts expose the narrower `re_tools` set immediately.
- Profile fields are persisted; old runs without `profile` and old configs with `[re]` still load. `--re`/`--no-re` and `makingrest re` are removed in 1.3.5; docs updated.
- REA catalog breadth remains as decided: Windows PE/native, .NET/Mono, Unity IL2CPP, Unreal, crashes are first-class; ELF/Mach-O are best-effort Ghidra; Android, browser/Electron/JS, firmware, Frida/GDB/rizin files, guided workflows, and Ghidra DB edits are dropped from model-facing tools and stay reachable via shell/bundled binaries.
- Deleting runs is permanent; live runs are protected; Windows file locks surface an error and keep that run's DB row. Upgrading over 1.3.0 may leave unused `tools\rea`/`tools\node` on disk; fresh builds exclude them because the stage is cleaned.
