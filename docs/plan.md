# Game-Cheat Workbench Plan

Status: research and plan only. No file outside `docs/` was changed.

**Legend.** `VERIFIED` = read in this repository or fetched upstream metadata; `INFERRED` = proposed design, estimate, or unexercised upstream behavior. Existing-code citations are `VERIFIED` against the cited path and line. The bundle pins, sizes, and installer details live in `docs/bundle.md`.

## 0. Invariants, Terms, and Topology

- **Harness boundary:** the harness reads target memory, analyses binaries, dumps classes, compiles, launches, and reads the screen. It never injects, hooks, or runs a component inside the game. Injection and hooking belong to the produced cheat.
- **Cheat Engine is required, not optional.** A patched stealth build is the harness's main scanner and debugger bridge. It runs hidden under neutral names; `docs/bundle.md` §8 lists the fork surface and detection vectors.
- **Modes describe the produced cheat.**
  - `external`: a separate EXE reads through a process handle, a read/write driver, Cheat Engine, or similar. No injection by the harness. Overlay, when present, is a separate window. Default and simplest.
  - `internal`: the cheat is a DLL plus a loader the model writes. The loader injects the DLL; the harness only builds and starts the loader.
  - `dma`: the cheat reads against a DMA card through a MemProcFS mount (or `vmm.dll` API with the same device). Screen, input, and launch are provided by the LAN agent, or by the capture-card plus Arduino-HID fallback.
- **Topology.** In external and internal modes the harness, game, and produced cheat normally share a machine. In DMA mode the game runs on the **paired machine** with the agent, and `[dma] launch = "paired"` (the default per the brief) stages and launches the produced cheat there against the card; `[dma] launch = "host"` covers the common two-PC layout where card, MemProcFS, harness, and cheat are all on the analysis host. `[dma] memprocfs_root` names the MemProcFS mount the harness helper reads; the agent never reads memory.
- **Independent axes.** Engine family and anti-cheat class are separate facts in the binary DB. No enum combines them, and no Rust branch names a title. Engine adapters switch on `EngineFamily`; detection/stealth decisions switch on `AntiCheatClass`. Unknown engine is the normal case and uses raw regions, scanning, and CE.
- **Generic degradation.** Anything that works on one engine says so in its result and returns a typed failure elsewhere. Unknown engine never fails a run.
- **Frozen surface.** `makingrest-tools` and core shared signatures stay frozen. New workbench capability is in new crates and helper binaries invoked through the existing `shell` tool. `stuck.rs`, the ledger, `makingrest-memory`, `eventlog.rs`, `supervisor.rs`, and `replay.rs` change only through additive, serde-defaulted, flagged fields or additive helpers. Config keys are additive only.

## 1. Current State and Verified Absences

| Capability | Current state |
| --- | --- |
| Live target memory | **Absent.** `makingrest-re` inspects files and minidumps through local views and REA (`crates/makingrest-re/src/lib.rs:1-10`, `probe.rs:1-8`). Search found no `ReadProcessMemory`, `WriteProcessMemory`, `VirtualQueryEx`, or `MiniDumpWriteDump` in `crates/`. |
| Target process listing | Only for UI capture and process names: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` in `crates/makingrest-control/src/windows/mod.rs:145-162`. No target process probe. |
| Injection / hooks | **Absent.** No remote-thread or write-memory call in the tree; harness currently only sees/controls windows (`makingrest-control`, `makingrest-core/src/desktop.rs`). |
| `Desktop` launch/kill | **Absent from the trait.** `Desktop` has monitors, windows, window_at, foreground, focus, capture, perform, ui_tree, read_text, close_window, locked, identify, and no launch/kill (`crates/makingrest-control/src/lib.rs:366-398`). `open_app` starts local processes inside `DesktopSession` (`crates/makingrest-core/src/desktop.rs:1755-1829`). |
| Remote agent | **Absent.** No `makingrest-remote` crate and no `makingrest-agent` reference in the workspace. |
| Payload and manifest | **Absent.** No payload manifest, install-root resolver, lazy verification, or cache. Installer stages only `makingrest.exe` and `makingrest-helper.exe` (`scripts/build-installer.ps1:29-40`). |
| Targeting probes | **Absent for live targets.** `makingrest-re::probe` returns file kind, hash, arch, candidate notes, and REA families (`probe.rs:42-59`, `65-108`); no process/anti-cheat/admin/capture/card/agent probe. |
| Modes / workbench config | **Absent.** `Config` has `[run]`, `[roles]`, `[re]`, and others with `deny_unknown_fields` (`crates/makingrest-models/src/config.rs:19-45`); no `[workbench]`, `[remote]`, `[dma]`, `[cheat_engine]`. `SupervisorSettings` has no workbench or mode field (`crates/makingrest-core/src/supervisor.rs:149-210`). |
| Dynamic command checks | **Caching hazard.** Command checks are memoized by the workdir tree and command text (`supervisor.rs:4597-4614`); a screen/memory check can return a stale verdict when the workdir is unchanged. |

## 2. Integration Points

| Surface | Location | Smallest insertion point | Blast radius |
| --- | --- | --- | --- |
| Toolbox construction | `crates/makingrest-cli/src/main.rs:1622-1648` (`toolbox`); called at `:1475-1485` and `:2124-2139` | Do not add native tools. New helpers are shell commands. If native tools are ever added, append `with_*` at `:1647`, but that changes frozen `makingrest-tools` and all toolbox tests. | None for helper binaries. `Toolbox::standard` stays untouched (`makingrest-tools/src/lib.rs:203-218`). |
| Tool registration and gating | `Toolbox` at `makingrest-tools/src/lib.rs:203-280`; `with_re` at `makingrest-tools/src/re.rs:46-55`; planner gating `supervisor.rs:1704-1761`, `PLANNER_KEEPS` `:705-718`, `EXECUTOR_ONLY` `delegate.rs:36`; read-only shell classifier `supervisor.rs:959-988`; screen-driver refusal `supervisor.rs:5083-5089` | Helpers are invoked as `$env:MAKINGREST_WB <subcommand>` through `shell`. The planner has read-only shell, so unknown write helpers count as writing (`is_read_only_command` returns false for unknown programs); executors do build/launch/verify. No registration change. | Planner sees read helpers; executors see all. Prompt guidance is the only gating addition. |
| System message assembly | Base prompt `supervisor.rs:669-698`; planner/desktop/re assembly `:1720-1761`; RE guidance `re_profile.rs:16-31`; card assembly `:1762-1785`; `Message::system` `:1796`; card refresh `:7294-7300` | Append `wbcore::prompt(settings.workbench)` after the `settings.re` block at `:1757-1761`. Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub workbench: Option<WorkbenchSettings>` at `:149-210`. | Old runs deserialize `None` and are byte-identical. Resume preserves or overrides mode at CLI `main.rs:1994-1996` and `:2120-2128`. Prompt must stay byte-stable within a run for prompt caching. |
| Config parsing | `Config` and sections `makingrest-models/src/config.rs:19-83`; `Config::parse`/`load` `:287-306`; app read/write `makingrest-app/src/defaults.rs:142-181`, `:200-338` | Add `WorkbenchSection`, `CheatEngineSection`, `RemoteSection`, `DmaSection` with `Option` fields and `#[serde(default)]`. Register them in `Config` because `deny_unknown_fields` is on. App Settings writes only its own keys and preserves the rest. | Additive only. If a phase is abandoned after users saved its keys, keep no-op section fields so old files still parse. |
| CLI arguments | `RunArgs` `makingrest-cli/src/main.rs:238-351`; `ResumeArgs` `:354-404`; desktop flags `desktop_cmd.rs:40-68` | Add `--mode <external, internal, dma>`, `--no-workbench`, `--dma-root`, and `--overlay-process` (or take them from `[workbench]`/`[dma]`). Default workdir stays "." for compatibility (`main.rs:287-288`); the app and workbench helper supply explicit paths. | Existing flags unchanged. The app translates its form through `StartRequest::run_args` (`makingrest-app/src/backend.rs:175-302`). |
| New run form | Draft/options `makingrest-app/ui/src/views/new-run.ts:17-27`, request build `:119-150`, More options `:270-287`; settings `views/settings.ts:245-249`; API types/calls `ui/src/api.ts:99-111`, `:158-212` | Add a Mode dropdown in More options and a default Mode in Settings. On DMA, show the Agent card (status, copy installer, pair, stale/unreachable fix). Send `mode` in `StartRequest`; app adds `--mode`. | UI/backend/additive Tauri commands only. CLI remains usable without the app. |
| Run dir creation | `paths::run_dir` `paths.rs:46-49`; run id/dir `main.rs:1423-1437`; `run_dir` in settings `:1471`; RE scratch `re_cmd.rs:218-219`; app launch log `backend.rs:423-479` | Before `start_run`/`resume_run`, create `<run_dir>\workbench\` and set `MAKINGREST_WORKBENCH_DIR` in the process environment inherited by `shell` children. Workbench helper writes session, snapshots, build output, and logs there lazily. | No core paths change. Run pruning (`paths.rs:66-99`) removes the folder with the run normally. |
| Check execution | `Supervisor::run_check` `supervisor.rs:4583-4616`; command runner `makingrest-goal/src/verify.rs:44-80`; visual check `supervisor.rs:4619-4690`; check memo `:4597-4614` | Keep checks as commands. A numeric verification runs as `makingrest-wb verify number ...` through `shell` (same command runner as other checks). Skip `checkmemo` reuse for workbench verification commands: add an additive `is_dynamic` predicate or check the known prefix when `settings.workbench` is on. | One additive branch in `supervisor.rs`; `makingrest-goal` unchanged. Exit 0 passes, non-zero fails. |
| Test layout | Inline `#[cfg(test)]` in modules; integration tests in `crates/*/tests`; fixtures in `fixtures/`; evals in `evals/`; desktop fake at `makingrest-control/src/fake.rs` | New crates carry unit tests and `tests/` fixtures: temp install roots, synthetic target process, `FakeDesktop` conformance, loopback TLS pair. No second machine required. Windows APIs are `cfg(windows)` with platform-neutral tests elsewhere. | Workspace tests stay green on Windows and Linux; agent/probe behavior tests skip or use fakes on Linux. |
| CI | `.github/workflows/ci.yml:42-50` fmt/clippy/build/test; `:54-71` installer build/upload | New crates are picked up by `crates/*`. Add `cargo clippy --workspace` coverage automatically. Installer job calls `scripts/build-payload.ps1` and caches `target\payload-cache`. Add a payload-manifest assertion and Windows-only agent/probe tests. | CI time grows with payload build and tests; cache archives. No release publication change is assumed. |

## 3. De-environmentalising Seams

| Assumption | Location | Seam |
| --- | --- | --- |
| REA tools found via `PATH` and common folders | `backends.rs:87-137` (`which`, `find_node`, `find_ghidra`, `find_ida`, `find_hopper`, `find_kuna`), `find_node` `:143-156`, `which` `:161-168`, `search_roots` `:244-327` | Resolve every bundled tool through `makingrest-payload` ids (`node`, `ghidra`, `jdk`, `rea`) from the manifest. Keep config overrides for unusual installs; no runtime PATH probe. |
| Node/JDK on `PATH` or `JAVA_HOME` during setup | `makingrest-re/src/setup.rs:103`, `:149-190`; `rea_env` adds Java to PATH `backends.rs:53-76` | Payload carries Node/JDK/REA. Runtime uses explicit `entry` and `run` paths from the manifest; only the child process gets tool-specific env. First-run fetch/cache replaces runtime install. |
| `curl`/`tar` via `SystemRoot` or `PATH` | `makingrest-re/src/components.rs:234-248`, `:260-290`, `:345-360` | Installer-time only if payload is bundled. Any runtime fetch uses an explicit Rust HTTP client or `%SystemRoot%\System32\curl.exe`/`tar.exe`; never a PATH lookup. |
| `pwsh.exe` PATH search, `sh`, `powershell.exe` | `makingrest-tools/src/shell.rs:105-149`, `152-162`, `186-235`; installer hooks `app/installer/hooks.nsh:42-53` | Keep the existing shell (it is the model's shell, not a bundled tool). Allow `MAKINGREST_POWERSHELL` override and prefer `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe` before bare name; installer hooks invoke the absolute `powershell.exe` path; helper commands use absolute payload path from `MAKINGREST_WB`. |
| `taskkill`, `tasklist`, `git`, `gh`, `explorer`, browser names | `makingrest-re/src/mcp.rs:447`; `core/src/inbox.rs:207,216`; `goal/src/git.rs:50,111`; `cli/src/main.rs:769`; `memory/src/project.rs:83`; `tools/src/github.rs:677`; `tools/src/killtree.rs:61`; `app/src/commands.rs:679-687`; `core/src/desktop.rs:2059-2068` | These are optional host tools, not payload. Use absolute `%SystemRoot%\System32\...` where applicable; config/env seams for git/browser; return typed `Unavailable { tool, fix }` instead of silently failing. Payload tools never resolve this way. |
| App finds CLI via `bin\`, exe dir, then PATH | `makingrest-app/src/backend.rs:112-137` | Root resolver from `MAKINGREST_ROOT`/exe-relative layout; PATH remains a dev-only last resort and is disabled when `MAKINGREST_PAYLOAD_ONLY=1` in tests. |
| `open_desktop` always constructs local `native_desktop` | `makingrest-cli/src/desktop_cmd.rs:134-146`, callers `main.rs:1529-1537`, `:2097-2104` | Backend factory chooses native Windows, remote agent, or capture-card/HID from mode and pairing config. `open_with` (`desktop_cmd.rs:148-181`) already accepts `Box<dyn Desktop>`. |
| `open_app` runs locally and requires a path inside `workdir` | `core/src/desktop.rs:1755-1829`; `app_path` `:1936-1955` | New `makingrest-wb launch` stages/launches local or via agent; existing `open_app` stays for local UI apps. In DMA guidance, do not call `open_app` for the game. |
| `workdir` defaults to `"."` | `makingrest-cli/src/main.rs:287-288`; app defaults to Desktop or `"."` `app/src/commands.rs:229-235`, `:757-759`; Desktop fallback `paths.rs:140-156` | Preserve CLI default for compatibility. App always sends a concrete `--workdir`; workbench helper resolves its root from `MAKINGREST_WORKDIR` (explicit per run) rather than the current directory. Remote staging uses an agent-side path, not the harness path. |
| State and run folders assume the harness filesystem | `paths.rs:14-49`; `main.rs:1423-1437` | `MAKINGREST_HOME` is the state override; `MAKINGREST_WORKBENCH_DIR` points helpers at the run's workbench folder. Agent has its own `%LOCALAPPDATA%\MakingRest\Agent` and staging folder; no run path is assumed on the game machine. |
| Local screen / HWND identity / local input | `control/src/lib.rs:194-209`, `:366-398`; prompt `core/src/desktop.rs:438-476`; Windows capture `windows/capture.rs:77-150`; `open_desktop` above | `Desktop` trait is already the seam for monitors/windows/capture/input/UI tree/read_text. Remote backend uses opaque agent-issued window ids; capture-card backend presents one synthetic window/monitor. `read_text` uses local OCR on a Windows harness and the agent's OCR endpoint on other harness hosts. |
| Same-machine visual checks and screenshot paths | `supervisor.rs:4619-4690`; `desktop.rs:789-816` | Visual checks already call `DesktopSession`, so they follow the selected backend. Build/launch numeric verification uses the same `Desktop` trait through a read-only helper. |
| Same-machine launch for executors | `makingrest-cli/src/launch.rs:25-58` (`current_exe`, `current_dir`) | Executors are harness-side processes and stay local. Only the produced cheat's launch crosses to the agent via `makingrest-wb launch`. |
| Hardcoded tool/package names | `makingrest-re/src/lib.rs:33-37`, `:121-136`; `components.rs:31-66`; app window filter `new-run.ts:211` | Tool ids and versions live in `payload/manifest.json` and `payload/pins.toml`. Engine and anti-cheat labels live in `payload/data/*.toml` keyed by patterns; title facts live in the binary DB keyed by SHA-256. No title string in Rust. |
| `MAKINGREST_*` and path env vars | `paths.rs:12`; `backend.rs:30`; `shell.rs:102`; `config.rs:14` | Add `MAKINGREST_ROOT`, `MAKINGREST_WB`, `MAKINGREST_WORKBENCH_DIR`; all are resolved once when a run starts and inherited by `shell`. Config keys remain the fallback. |

## 4. Target Detection Probes

Every probe returns a typed value or a typed failure with a `fix` string. The aggregate report uses `ProbeField<T> = { state: Ok | Skipped | Unavailable | Failed, value: Option<T>, failure: Option<TypedFailure> }` so that "unknown" is a normal outcome and a run does not abort.

| Probe | Return type | Typed failure | Home |
| --- | --- | --- | --- |
| Process + binary identity | `Result<ProcessTarget, TargetError>` with `pid`, image path, start time, arch, `BinaryId` SHA-256 | `TargetError::{NotRunning{name}, AccessDenied{pid, fix}, ImageUnreadable{pid}, HashFailed{path}}` | `crates/makingrest-target/src/probes/process.rs` |
| Architecture | `Result<Arch, TargetError>`: `X86`, `X64`, `Arm64` | `ArchUnknown{pid}`, `ArchUnsupported{arch}`, `Wow64QueryFailed{pid}` | `.../probes/arch.rs` |
| Anti-cheat class | `Result<AntiCheatObservation, ProbeError>`: `class: AntiCheatClass`, `labels`, `protected`, `evidence`; class is `None/UserMode/Kernel/DmaAware/Unknown` | `HandleProbeFailed{pid, code}`, `ProtectionQueryUnsupported{pid}`, `SignatureTableUnreadable{path}`; `Unknown` is a value, not an error | `.../probes/anticheat.rs`; labels from `payload/data/anti-cheat-signatures.toml` |
| Admin state | `Result<AdminStatus, ProbeError>`: `elevated`, `integrity` | `TokenOpenFailed`, `ElevationQueryFailed` | `.../probes/admin.rs` |
| Capture devices | `Result<Vec<CaptureDevice>, ProbeError>`: monitors/outputs, capture-card names/ids, `kind` | `EnumerationFailed{api}`, `CaptureUnavailable{reason, fix}` when selecting none | `.../probes/capture.rs` |
| DMA card identifiers | `Result<CardInfo, CardError>`: `id`, `model`, `firmware`, `transport`, `can_write` | `CardMissing{fix}`, `DriverMissing{name, fix}`, `LeechCoreLoadFailed{path}`, `DeviceOpenFailed{detail}`, `WriteUnsupported{card}` | `crates/makingrest-dma/src/probe.rs` |
| Agent presence/version | `Result<AgentStatus, AgentProbeError>`: `paired`, `reachable`, `device_id`, `agent_version`, `protocol`, `stale` | `AgentNotInstalled{fix}`, `AgentUnpaired{fix}`, `AgentUnreachable{endpoint, fix}`, `AgentStale{found, required, fix}`, `AgentProtocolMismatch{found, supported}`, `AgentTlsPinMismatch` | `crates/makingrest-target/src/probes/agent.rs` (uses `makingrest-remote` client types) |
| Cheat Engine visibility | `Result<CheatEngineStatus, ProbeError>`: process name, hidden windows, bridge pipe, driver loaded, `risk` | `CeNotRunning{fix}`, `CeBridgeUnreachable{pipe}`, `CeDriverUnavailable{service, fix}` | `crates/makingrest-target/src/probes/cheat_engine.rs` |

`makingrest-wb target probe --json` composes these; exit code is 0 for a complete report with unknowns and 2 only for usage/fatal errors. Engine family is a separate binary-DB fact (`Unknown` default), never a probe failure. For a DMA target the process and architecture probes read PID/module metadata from the MemProcFS root instead of local Win32 process APIs; admin/capture/card/agent probes still describe their own host side.

## 5. Cross-Cutting: Mandatory Stealth Cheat Engine

Cheat Engine is the default scan and trace engine. Stock CE is unusable for protected titles: its process name, window class, pipes, AppData/registry strings, and `dbk64.sys` driver are known. The fork surface, payload placement, and signing consequences are in `docs/bundle.md` §8.

- Phase 2 adds the hidden `makingrest-ce.exe --bridge` server and `makingrest-wb ce script|status|stop`. The bridge is a named pipe created by the patched CE fork; it accepts Lua and returns structured results. No harness code injects; CE operates as an external scanner/debugger.
- `makingrest-access` uses CE as a `MemoryAccess` root (`CeRoot`) for attach/scan/read/write and hardware-watchpoint tracing. `ProcessHandleRoot` and `DriverRoot` are lower-level alternatives for simple reads and anti-cheat fallback.
- CE is started hidden with no visible window, no splash, no ad/update traffic, and a neutral install folder. A fixture anti-cheat probe in CI checks process, window, pipe, and driver names. Real protected-title testing remains a release gate and a blocker.
- If the hidden CE process still blocks a title, `[cheat_engine] lifecycle = "short-lived"` starts CE for scanning and closes it before launch. This keeps CE mandatory while acknowledging that kernel anti-cheat can still detect an open CE.

---

## Phase 1 — Payload and Manifest

**Files to change**

- `scripts/build-installer.ps1:29-40` — build `makingrest-wb` and `makingrest-agent` release binaries (static CRT for the agent), invoke `scripts/build-payload.ps1`, and keep the existing CLI/helper stage layout.
- `scripts/build-installer.ps1:47-55` — sign staged payload executables before manifest generation; keep Tauri `signCommand` for app/CLI/helper/setup.
- `crates/makingrest-app/tauri.installer.conf.json:1-7` — add `../../target/installer-stage/payload` mapped to `payload`.
- `crates/makingrest-app/installer/hooks.nsh:15-40` — generalize `MAKINGREST_SET_ASIDE` to cover `payload\bin\makingrest-wb.exe` and the stealth CE executable.
- `.github/workflows/ci.yml:54-71` — run payload staging and cache downloads; assert the manifest exists in the unpacked installer.
- `crates/makingrest-cli/src/main.rs:1324-1330`, `:1967-1969` — set `MAKINGREST_ROOT` and `MAKINGREST_WB` for run/resume children; no tool registration change.
- `crates/makingrest-re/src/backends.rs:87-137`, `:161-168`, `:244-327` — resolve bundled Node/Ghidra/JDK/REA from the payload manifest first; keep configured overrides and legacy detection only for a source build without a payload.
- `crates/makingrest-re/src/setup.rs:89-115`, `:149-190`, `:286-338` and `crates/makingrest-re/src/components.rs:234-248` — report payload tools as installed and avoid runtime `npm`/`curl`/`tar` PATH lookup in bundled mode; use `%SystemRoot%\System32` or the payload entry when a fetch is unavoidable.
- `crates/makingrest-cli/src/re_cmd.rs:187-238` — point `[re] install_dir` and overrides at `payload\tools\rea` when the payload root exists.
- `crates/makingrest-app/src/backend.rs:112-137` — prefer `MAKINGREST_ROOT`/exe-relative `bin\makingrest.exe`; demote PATH to a dev-only fallback and disable it under `MAKINGREST_PAYLOAD_ONLY=1`.
- `crates/makingrest-re/Cargo.toml:10`, `crates/makingrest-cli/Cargo.toml:14`, `crates/makingrest-app/Cargo.toml:17` — add path dependencies on `makingrest-payload`/`makingrest-wbcore`; `Cargo.lock` follows.

**Files to add**

- `crates/makingrest-payload/{Cargo.toml,src/lib.rs,src/root.rs,src/manifest.rs,src/verify.rs,src/fetch.rs,tests/payload.rs}`.
- `crates/makingrest-wbcore/{Cargo.toml,src/lib.rs,src/ids.rs,src/mode.rs,src/error.rs}` (minimal shared ids/mode/error; taxonomy grows in phase 3).
- `crates/makingrest-workbench/{Cargo.toml,src/main.rs,src/cmd/payload.rs}` (binary `makingrest-wb.exe`; stable CLI wrapper).
- `payload/pins.toml` (pins, URLs, hashes, sizes, entry paths, runtimes, bundle verdicts), `scripts/build-payload.ps1`, `payload/manifest.schema.json`.
- `payload/data/git-revision.json`; license notices under `payload/licenses/`.

**Existing code to reuse**

- `makingrest-re/src/components.rs:31-66` for pinned components and `:129-217` for staging/hash/swap patterns.
- `paths::default_state_dir` `paths.rs:14-44`; app CLI discovery `backend.rs:112-137`; NSIS set-aside macro `hooks.nsh:15-35`.

**Acceptance test**

1. Build into a temp install root; `manifest.json` has entries for every row in `docs/bundle.md` and every `entry` exists.
2. Corrupt one file in a temp payload; the first `Payload::resolve(id)` returns `HashMismatch { tool, expected, actual, fix }`; startup and `--version` do not read that tool.
3. With `PATH` emptied, `makingrest-wb payload path ghidra` and `payload verify ghidra` resolve and verify from the install root.
4. `build-installer.ps1` produces an installer whose unpacked `$INSTDIR\payload\manifest.json` matches the staged manifest, and signing runs before hashing.

**Depends on:** none.

**Blockers:** payload size and installer time; signing command not known until a certificate exists; Tauri directory-resource mapping must be verified; CE fork build toolchain is introduced here and completed in phase 2.

**If abandoned halfway:** the existing installer still ships if the new resource mapping and build call are reverted. If only the manifest is missing, `Payload::resolve` returns `PayloadNotInstalled { root, fix }`; no existing run path changes.

## Phase 2 — Read a Value from a Running Game

**Files to change**

- `crates/makingrest-core/Cargo.toml:10-19` — add the workspace dependency on `makingrest-wbcore` only for the prompt/settings types.
- `crates/makingrest-core/src/supervisor.rs:149-210` — add `#[serde(default, skip_serializing_if = "Option::is_none")] pub workbench: Option<WorkbenchSettings>`; at `:1757-1761` append `wbcore::prompt` after RE guidance; update inline `SupervisorSettings` literals in tests mechanically.
- `crates/makingrest-cli/src/main.rs:238-351` — add `--no-workbench` (the initial workbench mode is external); at `:1444-1473` build `settings.workbench`; at `:1994-1996` and `:2120-2128` preserve it on resume. `--mode` selection for all three modes is finalized in phase 11.
- `crates/makingrest-models/src/config.rs:19-45`, `:287-306` — add `[workbench]` (`enabled`, `mode`, `verify_timeout_ms`) and `[cheat_engine]` (`lifecycle`, `driver_service`, `visible`) sections; all keys `Option`.
- `scripts/build-payload.ps1` / `payload/pins.toml` — stage the stealth CE fork and data files.

**Files to add**

- `crates/makingrest-wbcore/src/workbench.rs`, `src/prompt.rs` (initial workbench guidance: use `$env:MAKINGREST_WB`, never inject, save facts with source).
- `crates/makingrest-access/{Cargo.toml,src/lib.rs,src/roots/mod.rs,src/roots/process.rs,src/roots/ce.rs,src/value.rs,src/trace.rs,src/error.rs}`.
- `crates/makingrest-workbench/src/cmd/mem.rs` (`read`, `write`, `scan`, `trace-writer`), `src/cmd/ce.rs`.
- `scripts/build-cheat-engine.ps1`, `payload/patches/cheat-engine/*.patch`, `payload/data/cheat-engine/bridge-readme.txt`.
- `crates/makingrest-access/tests/read_target.rs`, `tests/fixtures/target.rs`.

**Existing code to reuse**

- `makingrest-re/probe.rs:65-108` for PE parsing/hash conventions; `windows/mod.rs:145-162` for `OpenProcess` style; `makingrest-tools/shell.rs:250-330` for the shell invocation path; `supervisor.rs:1720-1761` and `re_profile.rs:16-31` for the prompt append pattern; `Windows.Media.Ocr` not needed yet.

**Design**

- `MemoryAccess` trait: `info()`, `regions()`, `modules()`, `read(addr, len)`, `write(addr, bytes)`. `ProcessHandleRoot` opens with read/write/query rights and uses `VirtualQueryEx` + `ReadProcessMemory`/`WriteProcessMemory`; it never injects. `CeRoot` speaks to the hidden CE bridge with Lua for attach/read/write/scan. `mem regions` and `mem modules` expose typed region/module descriptors (base, size, protection, path, binary id).
- Value decoding covers `u8..u64`, `i8..i64`, `f32/f64`, `bool`, byte arrays, C strings, UTF-16 strings, fixed arrays, and endian selection. Partial reads return bytes plus a typed `PartialRead { wanted, got, addr }`. `mem ptr --base module+rva --offsets 0x10,0x18 --type u32` follows pointer chains with null/cycle checks and returns `PointerUnreadable { step, at, reason }`; `mem struct --layout name=offset:type,...` reads a field layout (later supplied by bindb/dump).
- CLI shape: `"$env:MAKINGREST_WB" mem read --pid <pid> --module <name> --rva <hex> --type <type> [--root ce|process] --json`. Output includes resolved VA, region, module, binary SHA-256, raw bytes, decoded value, and source `{tool, version, run_id}`.
- `trace-writer` sets a CE hardware breakpoint through Lua, captures the faulting instruction, RVA, registers, and stack, and returns `WriteSite`; no code patch and no injected module. If debugger attach is rejected, return `TraceUnavailable { reason, fix: "use makingrest-wb static xrefs" }`.
- CE is always available as the scanner; if its hidden process still blocks a title, short-lived lifecycle starts/stops it around the operation.

**Acceptance test**

1. Spawn `tests/fixtures/target.rs` holding known `u32`, `f32`, a pointer chain, and string values, and mutating one field from a known function; `mem read`, `mem ptr`, `mem struct`, `mem regions`, and `mem modules` return the exact values/descriptors by PID and module+RVA; `mem write` changes one and a second read confirms.
2. `trace-writer` returns the fixture's writer RVA (CE hardware watchpoint), or the typed degraded result when debugging is disabled.
3. The fixture enumerates processes/windows and fails if any name/title/class contains `cheat`/`Cheat Engine`; the harness reads successfully while the fixture stays alive.
4. Wrong PID returns `ProcessNotFound { pid }`; a protected/denied process returns `AccessDenied { pid, fix }`; blank `PATH` changes nothing.

**Depends on:** phase 1.

**Blockers:** kernel anti-cheat can still see CE's driver/handles and debug attach; CE fork build/Lazarus toolchain; fixture does not model kernel protection.

**If abandoned halfway:** helper commands and guidance are optional (`settings.workbench = None` keeps old behavior); existing CLI/tools untouched. If the CE fork fails, keep CE as a required payload item, return `CeUnavailable { fix }` for CE-root commands, and allow `--root process` reads.

## Phase 3 — Session and Taxonomy

**Files to change**

- `crates/makingrest-cli/src/main.rs:1423-1437`, `:1471` — set `MAKINGREST_WORKBENCH_DIR` to `<run_dir>\workbench`; `:1510-1512` and `:2094-2096` ensure the dir exists for a run/resume.
- `crates/makingrest-workbench/src/main.rs` — register `session` and `target` subcommands.
- `payload/data/anti-cheat-signatures.toml`, `engine-signatures.toml` — data-driven labels and hints.

**Files to add**

- `crates/makingrest-wbcore/src/{session.rs,taxonomy.rs,address.rs,source.rs}`.
- `crates/makingrest-bindb/{Cargo.toml,src/lib.rs,src/schema.rs,src/store.rs,src/facts.rs,tests/facts.rs}`.
- `crates/makingrest-target/{Cargo.toml,src/lib.rs,src/probes/mod.rs,src/probes/process.rs,src/probes/arch.rs,src/probes/anticheat.rs,src/probes/admin.rs,src/probes/capture.rs,src/report.rs}`.
- `crates/makingrest-workbench/src/cmd/{session.rs,target.rs}`; `tests/fixtures/target.rs` additions.

**Existing code to reuse**

- `makingrest-re/probe.rs:42-59`, `:166-191` for hash and Unity/UE sibling hints (as clues, not title facts).
- `makingrest-re/catalog.rs:18-28` for `EngineFamily` inspiration, but keep it independent of REA.
- `makingrest-memory/src/re_evidence.rs:89-137` for status ordering (`observed/inferred/confirmed/refuted`) and provenance shape; the memory store itself is not modified.
- `paths::run_dir` `paths.rs:46-49`.

**Design**

- `WorkbenchSession` at `<run_dir>\workbench\session.json` (atomic rewrite): schema, run id, mode, binary `{path, sha256, size, arch, image_base, pe_timestamp}`, process `{pid, start_time, arch}`, selected module ids, root kind, `Fact<EngineFamily>`, `Fact<AntiCheatClass>`, `Fact<AdminStatus>`, and revision. Engine and anti-cheat have separate confidence/evidence fields.
- Taxonomy: `BinaryId` (SHA-256), `ModuleId {name, binary_id}`, `Rva`, `Va {address, captured_at}`, `AddressRef` (`ModuleRva` primary, optional `Absolute` fallback), `PointerPath {base, offsets}`, `ValueType`, `StructId`, `FieldId`, `SignatureId`, `Provenance` (`StaticTool`, `RuntimeRead`, `Reflection`, `Derived`, `Human`), `Confidence`.
- Binary DB (`%LOCALAPPDATA%\MakingRest\binary.db`, SQLite via bundled `rusqlite`): `binaries`, `facts` (`binary_id`, `kind`, `key`, `value_json`, status, current revision), `fact_sources` (tool/version/command/run/session/evidence), `fact_revisions` (never overwrite; supersede). Keys are title-agnostic ids/names; all title-specific knowledge arrives as rows keyed by binary hash.
- `target probe --json` runs process, architecture, anti-cheat, admin, and capture probes and returns `EnvironmentReport` with typed failures. A missing process is `TargetError::NotRunning`; unknown engine/anti-cheat is a value.
- `session init` resolves binary hash, probes the process, creates/updates session and DB rows. `session attach <pid>` resolves `ModuleRva` against current module bases after relink/relaunch.

**Acceptance test**

1. Fixture target starts; `target probe --json` reports PID, arch, admin state, anti-cheat `Unknown` (or category), capture devices; absent target returns typed `NotRunning`.
2. `session init` stores the fixture hash; a read by `module+rva` works after restarting the fixture at a different base (ASLR) and resolves to the same value.
3. Writing the same fact from two tools produces two sources/revisions; `db` query shows both; no existing `makingrest-memory` file is opened for writing.
4. Unknown/unrecognized target returns `EngineFamily::Unknown`, `AntiCheatClass::Unknown` and still creates a session.

**Depends on:** phases 1-2.

**Blockers:** anti-cheat classification is heuristic and protected targets can deny query calls; no real protected game in CI; binary DB migration/backup policy must be set before first release.

**If abandoned halfway:** phase 2 raw reads by PID/address still work; no session file or DB, and later phases that need `BinaryId` cannot ship. A session file written by a newer build is ignored with a typed `SchemaTooNew { found, supported }`.

## Phase 4 — Driver Reads

**Files to change**

- `crates/makingrest-models/src/config.rs` — extend `[cheat_engine]` or `[workbench]` with `driver = "auto"|"ce"|"none"` and service name.
- `crates/makingrest-workbench/src/cmd/mem.rs` — accept `--root driver` and auto fallback ordering.
- `crates/makingrest-target/src/probes/anticheat.rs` — add loaded-driver evidence.
- `scripts/build-cheat-engine-driver.ps1` / `payload/pins.toml` — stage the renamed CE DBK driver and INF/device names.

**Files to add**

- `crates/makingrest-access/src/roots/driver.rs`, `src/driver/{acquirer.rs,ioctl.rs,service.rs}`.
- `payload/tools/cheat-engine-driver/` (renamed file + INF + device metadata), tests using a mock IOCTL layer.

**Existing code to reuse**

- Upstream CE fork paths `DBKKernel/DBK64.inf`, `DBKKernel/DBKDrvr.h`, `DBKKernel/DBKDrvr.c`, `DBKKernel/DBKFunc.c` (verified present at CE tag 7.5); `windows` crate patterns in `makingrest-control/src/windows/`.
- `makingrest-wbcore` `MemoryAccess`/`Error` types; no new kernel driver is authored by the harness.

**Design**

- The harness acquires the CE driver or an explicitly configured read/write driver; it does not ship its own new driver beyond the CE fork's DBK service and its device handle. Acquisition order: configured existing service -> bundled stealth DBK service -> CE bridge -> process handle. Admin-only service load offers one elevation prompt and records the result; no elevation means typed `DriverNeedsAdmin { service, fix }` and automatic fallback.
- `DriverRoot` opens the device handle, exposes `read`/`write`/`regions` through the driver protocol, and reports `writable`. Driver is loaded lazily on first driver read and stopped on session close if this session started it.
- Typed failures: `DriverNeedsAdmin`, `ServiceStartFailed { code }`, `DeviceOpenFailed { name }`, `DriverReadFailed { addr, len, code }`, `DriverWriteUnsupported`, `DriverVersionMismatch`.
- Driver lifecycle and name are logged with device/service name so `target probe` can show anti-cheat exposure.

**Acceptance test**

1. On a Windows test machine with admin, `mem read --root driver` equals the process-root value on the fixture; stopping the session leaves no running service started by the test.
2. As a non-admin, the command returns `DriverNeedsAdmin { service, fix }` and falls back to CE/process; the value is still read.
3. Invalid address returns typed `DriverReadFailed`, not a crash; missing service returns `ServiceStartFailed` with the command to repair.
4. No PATH lookup; driver path, INF, and service name come from the manifest and config.

**Depends on:** phases 2-3.

**Blockers:** loading the CE driver needs admin; renaming a signed `.sys` does not change its hash, so kernel anti-cheat can still identify it; rebuilding the driver requires a trusted signing chain (test-signing or an EV cert). Driver reads can also be blocked by IOMMU/DMA protections.

**If abandoned halfway:** CE and process roots remain the default. If the driver service is missing, `--root driver` returns a typed failure and the auto path continues with CE/process; no session or DB migration is needed.

## Phase 5 — Engine Dumps

**Files to change**

- `payload/pins.toml` / `scripts/build-payload.ps1` — stage Zircon, Il2CppDumper, dnSpyEx, UE4SS, Dumper-7, Frida, and `payload/data/engine-signatures.toml`.
- `crates/makingrest-workbench/src/main.rs` — register `dump`.
- `crates/makingrest-bindb` — add bulk class/field upsert using `Provenance` and revisions.
- `crates/makingrest-wbcore/src/prompt.rs` — mention `dump` and engine families.

**Files to add**

- `crates/makingrest-dump/{Cargo.toml,src/lib.rs,src/model.rs,src/adapters/mod.rs,src/adapters/zircon.rs,src/adapters/il2cpp.rs,src/adapters/mono.rs,src/adapters/unreal.rs,src/adapters/generic.rs,src/import.rs,tests/dumps.rs}`.
- `crates/makingrest-workbench/src/cmd/dump.rs`.
- `fixtures/dumps/{zircon-mini.json,il2cpp-mini/}` synthetic/golden inputs for tests.

**Existing code to reuse**

- `makingrest-re/probe.rs:166-191` only as file-layout hints; engine family still comes from DB/probe facts.
- `makingrest-memory/src/re_evidence.rs:89-137` status semantics; `makingrest-bindb` upsert API from phase 3.
- Zircon external CLI (`zircon fingerprint --pid`, `zircon dump --pid --script --defaults -o <json>`) is the default external route.

**Design**

- Normalized `EngineModel { engine, binary_id, source, classes: [Class {name, parent, size, fields: [Field {name, offset, ty, size, access, static_address}], methods}], enums }`. All offsets are stored with source and confidence; no title-specific struct definitions in Rust.
- Adapter selection uses the binary's `EngineFamily` fact and available files:
  - Unreal / Unity IL2CPP / Unity Mono: try external `zircon.exe dump` first (no injection in default path). Zircon also produces `.usmap` and JSON/SDK; parse JSON or use `zircon` as input.
  - IL2CPP offline: `Il2CppDumper.exe <GameAssembly.dll> <global-metadata.dat> <out>` when the user provides/points at the metadata; parse JSON/generated header.
  - Mono/.NET: `dnSpy.Console.exe` or dnSpy metadata dump for classes/fields; offsets remain `inferred` until confirmed at runtime.
  - Unreal without a working external dump: ingest UE4SS/Dumper-7/Zircon outputs produced by the produced cheat or by the user (`dump import <file>`); if none, return typed `DumpUnavailable { engine, reason: "needs an in-game dumper", fix: "run makingrest-wb dump import or use the bundled Dumper-7 inside the produced cheat" }`. Frida, UE4SS, and Dumper-7 are not run by the harness in the default dump path.
  - Unknown engine: typed `EngineUnknown { binary_id }`, no error abort; raw scans and CE remain the path.
- Runtime confirmation: `mem struct --struct <name> --ptr <addr>` reads fields using the dumped layout and records each successful field read as `Confirmed`; mismatches mark the layout `Refuted` and keep it in history.
- Remote-target dumps: when the game is on the paired machine, PID-based dumpers (`zircon dump --pid`, an in-game dumper, or a user-run dumper) run on that machine and the resulting JSON/SDK file is ingested with `dump import`. Offline file dumpers (`Il2CppDumper`, `dnSpyEx`) run locally on files copied from the target. The harness's local `--pid` path is for same-machine targets.
- Typed failures: `DumpToolFailed { tool, exit, log, fix }`, `DumpMetadataMissing { expected, fix }`, `DumpUnsupportedLayout { engine, detail }`, `DumpImportInvalid { path, line }`.

**Acceptance test**

1. Import `fixtures/dumps/zircon-mini.json` for a fixture binary; `dump show` lists classes/fields with source `zircon@0.10.0`; `mem struct` reads the fixture's live field value at the dumped offset and marks it confirmed.
2. Run `makingrest-wb dump <fixture>` where no engine is known: returns `EngineUnknown` with exit 0 and no error event; raw read still works.
3. Import a second, conflicting layout as `inferred` does not overwrite a confirmed layout; both revisions are visible.
4. A fixture process checks that the default `dump` path does not load an unexpected module into itself (no injection by harness).

**Depends on:** phases 2-3 (and phase 1 payload).

**Blockers:** Zircon and engine dumpers need per-engine support and may fail on protected/encrypted metadata; no real UE/Unity game in CI; injected dumpers are only valid when used by the produced cheat; offsets from metadata may need runtime confirmation.

**If abandoned halfway:** sessions/bindb and raw reads still work; `dump` returns `DumpUnavailable`; engine family stays `Unknown` and scanning is the default. No core/tool signatures change.

## Phase 6 — Goal-to-Field

**Files to change**

- `crates/makingrest-workbench/src/main.rs` — register `goal` commands.
- `crates/makingrest-workbench/src/cmd/mem.rs` — add `snap` and `diff` operating on a session/binary id.
- `crates/makingrest-wbcore/src/prompt.rs` — tell the model the snapshot/diff loop and to bind fields with source.
- `crates/makingrest-target`/bindb — no new schema; reuse fact kinds `field`, `struct`, `address`, `finding`.

**Files to add**

- `crates/makingrest-workbench/src/goal/{plan.rs,diff.rs,rank.rs,mod.rs}`.
- `crates/makingrest-access/src/snapshot.rs` (region/module-bounded snapshots and typed diff).
- `crates/makingrest-workbench/tests/goal_to_field.rs`.

**Existing code to reuse**

- Existing desktop tools (`click`, `press_key`, `screenshot`, `ui_tree`) for triggering game state; no new tool schema.
- `makingrest-perception` `Frame`/hash (`crates/makingrest-perception/src/frame.rs`) for before/after screen evidence; `makingrest-control/src/fake.rs` for tests.
- Bindb `StructLayout`/`Field` and CE/range scan from phases 2-5.

**Design**

- `goal plan --goal "<text>"` returns ranked `FieldCandidate`s from bound DB fields, engine dump fields, static symbols, and prior `goal` bindings. Ranking uses token overlap, known type/range, pointer validity, delta sign, and goal-relevant words; it contains no title names.
- The model drives the trigger with existing desktop tools between `mem snap --tag before` and `mem snap --tag after`. `mem diff` compares snapshots per module/region with type-aware filters (integer delta, float epsilon, pointer-looking values) and returns changed addresses with old/new values and nearby struct field matches.
- `goal bind --struct <Class> --field <name> --address <AddressRef> --evidence <snap ids>` writes a `FieldBinding` to the session and DB with source `goal-snapshot-diff + runtime-read`. Confirmation requires a second read or a second delta.
- Unknown engine/default path: snapshots scan only readable, non-image regions selected by the helper and CE filter; a candidate is `Unbound { reason }` when no struct/dump matches, not a failure.
- `goal` never injects; it reads memory and asks the model to use the already-approved desktop tools.

**Acceptance test**

1. Fixture target changes a known health field after a fixture key/action; snapshot-before, action, snapshot-after, diff ranks the true field within the returned candidates and `goal bind` stores the pointer path + offset with both snap spots as evidence.
2. When the fixture has no matching struct, the result includes an `Unbound` candidate and the run continues; no title-specific Rust branch exists.
3. Two identical snapshots return an empty diff with typed `NoChange { regions_scanned }`, not a false candidate.

**Depends on:** phases 2, 3, 5.

**Blockers:** heap churn and multi-threaded writes create noise; a fast-changing value may require CE's pointer-scan rather than coarse snapshots; protected targets may deny bulk region reads; OCR/UI triggering remains model-driven.

**If abandoned halfway:** raw `mem read`/`mem diff` and dump queries still work; only `goal plan/bind` is absent. Sessions and bindb remain valid; no tool or prompt dependency for earlier phases.

## Phase 7 — Agent Crate

**Files to change**

- `payload/pins.toml` / `scripts/build-installer.ps1:29-40` — stage `makingrest-agent.exe`, verify static CRT, record version/protocol in the manifest.
- `crates/makingrest-workbench/src/main.rs` — register `agent` subcommands (`status`, `pair`, `unpair`, `copy`).
- `crates/makingrest-app/tauri.installer.conf.json` — already covered by tree resource in phase 1; no new resource mapping.

**Files to add**

- `crates/makingrest-remote/{Cargo.toml,src/lib.rs,src/protocol.rs,src/framing.rs,src/tls.rs,src/pairing.rs,src/client.rs,src/server.rs,src/desktop_local.rs,src/approval.rs,src/log.rs,src/bin/makingrest-agent.rs,src/ocr.rs,tests/conformance.rs,tests/loopback.rs}`.
- `crates/makingrest-target/src/probes/agent.rs` (phase 8 uses the client types).

**Existing code to reuse**

- `makingrest-control/src/lib.rs:366-398` `Desktop` trait and shared types (`Monitor`, `WindowInfo`, `CaptureTarget`, `Capture`, `Action`, `UiNode`, `TextLimits`, `TextLine`); `ControlError` `:330-357`.
- Windows implementation `makingrest-control/src/windows/mod.rs:92-110`, `:334-398`; capture `windows/capture.rs`; input `windows/input.rs`; OCR `windows/ocr.rs:14-104`; fake backend `control/src/fake.rs`.
- `Frame`/PNG from `makingrest-perception`; `rustls` 0.23 already in `Cargo.lock`.

**Design**

- `RemoteDesktop` implements the existing `Desktop` trait exactly; `backend()` returns `"remote"`. No tool schema or `Desktop` signature changes are needed for screen, windows, UI tree, input, capture, identify, and lock state.
- Extra protocol methods cover what `Desktop` lacks or needs forwarding for: `StageBegin/Chunk/Commit`, `Launch`, `Kill`, `ApproveWindow`, `Ping`, `WindowAtInput`, `WindowPassesInput`, `Ocr`, and `Hello`. `makingrest-control` `open_app` is local (`desktop.rs:1755-1829`), so remote launch lives in `makingrest-wb launch`/phase 10, not in a changed tool.
- Wire format: TLS 1.3 (`rustls`, ring provider) over TCP; length-prefixed frames `u32` big-endian + `u8` version/type + JSON payload (or compact binary for frames). Maximum frame 64 MiB. Request ids correlate replies.
- Timeouts: connect 3 s, Hello 5 s, capture 15 s, UI tree 20 s, input/window ops 5 s, launch 60 s, idle 60 s. Read-only ops may retry once; mutating ops (`perform`, `focus`, `close_window`, `launch`, `kill`) are never auto-retried; a timeout after send returns `DeliveredUnknown { op, request_id }`.
- Reconnect: read-only ops reconnect with backoff 0.5/1/2/4/8 s (max 15 s); a mutating op after reconnect returns `ConnectionRestored` only after re-handshake and approval check.
- Agent refuses: non-TLS connections, unpaired requests (except pairing/hello), operations before window approval (read-only allowed once paired), actions outside the approved window, paths outside its staging folder, oversized frames, replay/wrong request state, unknown ops, and any memory read (agent has no memory dependency at all).
- Agent binary: Win32 subsystem, no console, static CRT, no service, no admin; a single-instance named mutex; starts hidden as a background process after pairing.
- Agent `read_text`: on a Windows harness, run local Windows OCR on the captured `Frame` using the logic in `control/windows/ocr.rs:14-104`; no frame round trip. On a non-Windows harness, send the frame to the agent's OCR endpoint and return `TextLine`s. The extra endpoint is internal to the remote backend and does not change the `Desktop` trait.
- Logging: JSONL `%LOCALAPPDATA%\MakingRest\Agent\agent.log` records `{at, device_id, op, window_id, result, bytes}`; typed text is logged by length only; rotate at 1 MiB × 3. Harness client can mirror the same records to `<run_dir>\workbench\remote-actions.jsonl`.

**Acceptance test**

1. `cargo test -p makingrest-remote` passes on Windows and Linux with a `FakeDesktop`: protocol roundtrip, malformed/oversized frames, trait conformance for every `Desktop` method, refusal before pairing/approval, timeouts, and reconnect.
2. Windows-only test runs the actual `makingrest-agent.exe --desktop fake --bind loopback --port 0`; the harness client implements every `Desktop` method against it with no second machine.
3. Binary check: no `VCRUNTIME140.dll`/`MSVCP140.dll` import (static CRT), no memory-access dependency in `cargo tree`, and estimated exe size under 12 MB.

**Depends on:** phase 1 for packaging; otherwise independent of phases 2-6.

**Blockers:** rustls/ring/windows binary size; Windows API tests cannot run on Linux CI; TLS/frame code is security-sensitive and needs review; no real LAN until phase 8.

**If abandoned halfway:** external/internal local runs continue unchanged; no tool depends on the agent. DMA surface returns `AgentUnavailable { fix }`; agent exe can remain in the payload without being called.

## Phase 8 — Agent Pairing

**Files to change**

- `crates/makingrest-remote/src/{pairing.rs,tls.rs,server.rs,client.rs}` — pairing state machine, pinned certs, SAS, reconnect handshake.
- `crates/makingrest-target/src/probes/agent.rs` — presence/version probe using client handshake.
- `crates/makingrest-models/src/config.rs:19-45` — add `RemoteSection` (`endpoint`, `port`, `device_id` optional) and pairing store path convention.
- `crates/makingrest-workbench/src/cmd/agent.rs` — `status`, `pair`, `unpair`, `probe`.
- `crates/makingrest-remote/src/protocol.rs` — `Hello` version fields.

**Files to add**

- `crates/makingrest-remote/src/{crypto.rs,sas.rs,pin_store.rs,transport.rs}`, `tests/pairing.rs`, `tests/version.rs`.
- Harness pairing file `%LOCALAPPDATA%\MakingRest\remote\<device_id>.json` (DPAPI-protected client key, endpoint, pin, agent version/protocol). Agent pairing file `%LOCALAPPDATA%\MakingRest\Agent\pairing.json`.

**Existing code to reuse**

- `rustls` 0.23 and `ring` in `Cargo.lock`; `rcgen` added for self-signed cert generation; `windows` DPAPI (`CryptProtectData`/`CryptUnprotectData`) if available, else user-ACL file with explicit note.
- `makingrest_models::keys` pattern for user-only secret storage, but pairing keys are not model provider keys; keep separate.

**Design**

- **Transport:** agent binds only to operational private IPv4 addresses (`10/8`, `172.16/12`, `192.168/16`; optional link-local) discovered with `GetAdaptersAddresses`, never `0.0.0.0` when a private address exists. It rejects peers outside attached subnets. Default TCP port 43655; a busy port returns `PortInUse { port, fix }`.
- **Certificates:** each side generates a self-signed cert/key on first run. Pairing uses TLS 1.3 with no prior trust; the 6-digit comparison code (SAS) is derived from both certificate fingerprints, both nonces, and the TLS exporter. Both sides display the same six digits; at least one action on each side is required to confirm. A mismatch in either display, expiry (>2 min), or three failed attempts aborts. Pairing is single-use: after success the pairing endpoint closes until unpair.
- **Mutual auth after pairing:** both sides pin the other's certificate fingerprint and public key. Every reconnect is mTLS with those certs; a changed cert returns `AgentTlsPinMismatch`. Each request includes the paired `device_id` and a fresh request id; agent verifies both and logs the device id with every action.
- **Approval gate:** unpaired = pairing/hello only. Paired = read-only screen/window/UI operations. Input, focus, close, launch, and kill require an approved window/process chosen on the agent side; the agent checks the same window bounds before forwarding input. Harness `Guard` remains the outer scope check.
- **Version handshake:** every connection starts with `Hello { protocol: 1, agent_version, harness_version, device_id, capabilities }`. The harness compares `agent_version` to the manifest entry and `protocol` to its constant; the agent rejects a harness with an unsupported protocol. Typed failures: `AgentStale { found, required, fix }`, `AgentNewer { found, supported, fix }`, `AgentProtocolMismatch { found, supported, fix }`, `AgentUnreachable { endpoint, fix }`, `AgentUnpaired { fix }`, `PairedToOtherHarness { expected, found, fix }`. Each `Display` includes the concrete repair (copy the payload exe path, start the agent, or unpair/re-pair).
- **Logging:** pairing start/confirm/reject and every remote action are logged with device id; secrets/codes are not logged (code is a SAS displayed only).

**Acceptance test**

1. Two in-process nodes pair over loopback (test-only loopback bind): both compute the same six digits, both confirm, state is single-use; a second pairing request returns `AlreadyPaired`; expiry and three wrong confirms return typed failures.
2. After pairing, wrong client cert, wrong pin, wrong device id, and an unsupported Hello protocol all fail before any screen/input operation; a stale version returns a message containing the exact payload path to copy.
3. Listener test checks no wildcard bind in normal LAN mode and that a non-private peer is refused; loopback is allowed only under the explicit test switch.
4. Every request creates a log record containing `device_id`; unpaired read requests and unapproved input requests are refused with typed codes.

**Depends on:** phase 7.

**Blockers:** multi-homed LAN selection/interface changes; firewall/NAT/VPN addresses; DPAPI availability; no real LAN in CI; short-code brute-force reasoning needs rate limiting and single-use enforcement.

**If abandoned halfway:** agent remains installable/runnable only in fake/test mode; harness can still use local desktop. Pairing files are ignored by other modes; `agent probe` returns `AgentUnpaired`/`AgentNotInstalled` with fix.

## Phase 9 — Agent Install

**Files to change**

- `crates/makingrest-app/ui/src/views/new-run.ts:17-27` (Draft), `:119-150` (request), `:270-287` (More options) — add the Mode picker with its DMA option (phase 11 completes all three modes); when DMA is selected, the Agent panel appears.
- `crates/makingrest-app/ui/src/views/settings.ts:245-249` — add a Workbench/Agent section matching the existing RE card pattern; `defaults.rs:18-67`, `:142-181`, `:332-338` — default mode and persisted workbench/settings keys.
- `crates/makingrest-app/ui/src/api.ts:99-111`, `:158-212` — `StartRequest.mode`, `AgentStatus`, `agentCopy`, `agentPairStart`, `agentPairConfirm`, `agentUnpair`, `agentStatus`.
- `crates/makingrest-app/src/commands.rs:225-250` and nearby commands — Tauri commands wrapping `makingrest-remote` install/pair helpers; `backend.rs:175-302` — pass `--mode` and workbench/agent options into CLI args.
- `crates/makingrest-remote/src/{install.rs,uninstall.rs,shortcut.rs,firewall.rs,installer_ui.rs}` — installer/uninstaller.

**Files to add**

- `crates/makingrest-remote/src/{install.rs,uninstall.rs,shortcut.rs,firewall.rs,installer_ui.rs,control_pipe.rs}`.
- `crates/makingrest-app/ui/src/agent-panel.ts` (or equivalent view component).
- Tests: `crates/makingrest-remote/tests/install.rs`, `crates/makingrest-app/src/backend.rs` inline tests, UI type/build checks.

**Existing code to reuse**

- Tauri command pattern in `commands.rs` (e.g. `start_run` `:225-250`, `re_status`/`re_install` `:703-745`), `desktop_folder()` `:757-759`, `backend::run_cli` `:150-168`, app `reCard` UI pattern `settings.ts:254-304`, file dialog plugin already used in `new-run.ts`.
- `paths::desktop_dir` `paths.rs:140-156`; installer resource layout from phase 1.

**Design**

- **Harness DMA dropdown.** The DMA Install flow is the first-run mode of `makingrest-agent.exe` offered here. The panel has an "Install agent" button with a Copy action that writes `makingrest-agent.exe` from `payload\bin\` to a folder the user chooses (default Desktop/removable drive), showing version and SHA-256, plus an option to run the installer on this machine. On the game PC, running that exe does the install work below: writes the installed exe and shortcut, offers the firewall rule, shows the pairing code, waits for the pair, and closes. The panel also has a `Pair` area: endpoint field (`host:port`), connection, six-digit code display, Confirm button, and status/pill (`not installed`, `waiting`, `paired`, `stale`, `unreachable`). Stale/unreachable errors display the typed fix text verbatim.
- **Agent first-run installer** (when `makingrest-agent.exe` has no installed marker):
  1. Copies itself to `%LOCALAPPDATA%\MakingRest\Agent\makingrest-agent.exe` (atomic replace; preserves existing pairing keys on update), and creates the shortcut `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\MakingRest Agent.lnk` using `IShellLinkW` (no PowerShell dependency). Also creates a Start Menu uninstall shortcut.
  2. Offers a firewall checkbox/button: "Allow through Windows Firewall (private networks)". If accepted, it elevates only the firewall command and adds the rule `MakingRest Agent`, program = installed exe, direction in, action allow, protocol TCP, profile private, remoteip localsubnet, enabled. If refused, the installer records `firewall_rule = false` and explains the Windows prompt.
  3. Starts the LAN listener, displays the endpoint and the six-digit code; waits for the harness to connect and for both Confirm actions; writes pairing; launches the installed exe hidden; closes the installer window. If pairing is not completed, Cancel exits without leaving a half-installed firewall rule.
- **Uninstall path.** Start Menu "Uninstall MakingRest Agent" or `makingrest-agent.exe --uninstall`. Stops the background instance through the local control pipe, removes the firewall rule by name + program (elevating if the rule exists), deletes the Startup and Start Menu shortcuts, removes the HKCU uninstall entry, pairing file/keys, logs, and install directory. Self-delete is handled by a copied helper in `%TEMP%` or `%SystemRoot%\System32\cmd.exe /c` (absolute path), not PATH. It removes only its own named rule.
- **SmartScreen story.** Agent may ship unsigned at first, matching the unsigned installer. Harness-copied bytes generally have no MOTW; direct download/zip does, so UI text says "More info → Run anyway" while unsigned and shows SHA-256/version. When `MAKINGREST_SIGN_COMMAND` is set, the agent is signed separately before the manifest as in `docs/bundle.md` §6.
- **No admin, no service:** the agent is a user process in the Startup folder; only the optional firewall add/remove elevates.
- **Version update:** the installer detects an existing installed version; same protocol keeps pairing and replaces the exe; incompatible protocol clears pairing and asks to re-pair. The harness handshake reports stale until the new exe is copied and run.

**Acceptance test**

1. `makingrest-agent.exe --install --localappdata <temp> --startup <temp> --no-elevate` copies itself, creates a valid `.lnk`, writes an HKCU-like uninstall record, and records the firewall offer without requiring admin.
2. `--uninstall` with a fake firewall command removes the exe, config, shortcut, and the recorded rule; a second uninstall is idempotent.
3. Pair a temp harness against the installed copy over loopback: installer waits, both codes match, both confirm, agent relaunches hidden, installer closes. Stale-version test shows the payload-path fix in the UI.
4. Manual Windows acceptance: firewall rule appears under Private profile with `localsubnet`, is removed by uninstall; unsigned SmartScreen text matches the UI guidance.

**Depends on:** phases 7, 8, and 1 for the payload exe.

**Blockers:** firewall changes need UAC even though the agent runs unprivileged; unsigned SmartScreen warnings; self-delete on Windows; shortcut COM implementation; code-signing certificate; the user may refuse the agent, in which case phase 12 must offer capture card + Arduino HID.

**If abandoned halfway:** the CLI can still copy/pair/uninstall `makingrest-agent.exe`; the app simply has no Agent panel. Pairing files and config from the unfinished UI are ignored by non-DMA modes. If the installer UI half-ships, running the exe without an install marker still opens the existing control window and can be paired manually.

## Phase 10 — Build and Launch

**Files to change**

- `crates/makingrest-workbench/src/main.rs` — register `build`, `launch`, `verify`.
- `crates/makingrest-control/src/lib.rs:44-52` — keep existing `Approval` variants and use process/title approval for explicit overlay capture; no new approval variant is required. At `:366-398` add defaulted trait methods `window_at_input(x, y)` and `window_passes_input(window)` (backends that do not implement them fall back to `window_at`/false).
- `crates/makingrest-control/src/guard.rs:57-63`, `:196-215`, `:291-330`, `:497-523`, `:527-540`, `:547-576`, `:590-628`, `:664-...` — use input-aware hit testing and skip click-through overlay windows in point checks, raise logic, default window picking, and foreground checks; keep explicit overlay capture.
- `crates/makingrest-control/src/windows/mod.rs:334-341` — implement `window_at_input` by enumerating top-level windows in z-order and skipping invisible/minimized and `WS_EX_TRANSPARENT` (layered click-through) windows; implement `window_passes_input` via extended styles. `RemoteDesktop` forwards both methods to new agent protocol ops; `FakeDesktop` and other backends use the default implementations.
- `crates/makingrest-core/src/desktop.rs:105-109`, `:851-875`, `:1341-1360` — keep settle for actions; add no new core signature. `:1755-1829` `open_app` remains local; new launch uses the workbench helper.
- `crates/makingrest-core/src/supervisor.rs:4597-4614` — skip `checkmemo` reuse for `makingrest-wb verify` commands when workbench is on (additive predicate).
- `crates/makingrest-cli/src/desktop_cmd.rs:40-68` — add `--overlay-process`/`--overlay` scope option if the model needs to approve a separate overlay process at run start; config `[workbench] overlay_process` additive.
- `payload/pins.toml` / `scripts/build-payload.ps1` — stage clang/lld, `sysroot\win-x64`, ImGui, overlay base, and templates.

**Files to add**

- `crates/makingrest-workbench/src/cmd/{build.rs,launch.rs,verify.rs}` and `src/build/{toolchain.rs,templates.rs,manifest.rs}`.
- `payload/templates/{external,internal,dma,overlay-d3d11}/...` with `cheat.toml` examples.
- `crates/makingrest-control/tests/overlay_guard.rs`; `crates/makingrest-workbench/tests/build_launch.rs`.
- `payload/sysroot/win-x64/` build script `scripts/build-sysroot.ps1` (or pinned extraction step).

**Existing code to reuse**

- `makingrest-tools/src/lib.rs`: `run_program` is direct, no shell (`shell.rs:294-330`); use absolute payload paths.
- `DesktopSession::settle` `core/src/desktop.rs:851-875`; `SETTLE_MAX` 700 ms, `SETTLE_POLL` 30 ms, `SETTLE_MATCHES` 2 (`:105-109`); `wait_for_screen` `:1341-1360`.
- Guard hit testing `control/src/guard.rs:497-523`; capture masking `:291-330`; `open_app` auto-approval `core/src/desktop.rs:1778`; `FakeDesktop` for tests; `perception::Frame`/`VisualJudge` (`makingrest-core/src/judge.rs`) for numeric visual fallback.
- Agent staging/launch methods from phase 7.

**Design**

- **Build.** `makingrest-wb build --run <id> --spec cheat.toml` reads a title-agnostic build spec (mode, arch, sources, includes, libraries, outputs, overlay). It invokes bundled `clang++.exe`/`lld-link.exe` with absolute payload paths and `-isystem payload\sysroot\win-x64\include`; no PATH, no installed Visual Studio. `external` builds an EXE; `internal` builds a DLL and a loader EXE; `dma` builds the DMA scaffold EXE; `overlay-d3d11` links ImGui + D3D11 base. Build logs are capped like shell output.
- **Launch.** Local launch starts the EXE or loader directly (no shell, no injection) with a working directory under the run's workdir or staging. Remote launch stages the artifact plus dependencies to the agent's per-run staging folder, verifies hashes, calls `Launch`, and returns PID. Internal mode starts the loader; the loader injects the DLL. The harness never injects.
- **Numeric verification.** `makingrest-wb verify number --window <title> [--overlay <title>] --expect <n> [--range a..b] [--timeout 5s] [--revert write:<addr>=<old>|key:<combo>]` uses the selected `Desktop` backend read-only:
  1. Try `ui_tree` on the window and match an edit/static/text value to the expected number.
  2. Otherwise capture and OCR with `Desktop::read_text`; normalize signs, decimal separators, and leading/trailing text; require two consecutive matching reads.
  3. If OCR is unavailable or ambiguous, pass the cropped frame to the existing visual judge (`VisualJudge`/`judge.rs`) with an exact numeric description.
  4. Poll every 100 ms until timeout instead of relying on `settle`: settle only means pixels stopped changing and returns after at most 700 ms (`desktop.rs:105-109`), while a cheat overlay or memory update can appear later or animate. `wait_for_screen` also returns on stability, not on a value.
  5. On mismatch, revert through the configured action: write the old value back through the writable root (CE/driver/process/MemProcFS) and re-read to verify, or send the configured input key through the desktop backend and re-verify. If neither works, return typed `RevertFailed { observed, expected, attempted }` and leave a session note.
- **Guard changes for an overlay that is not the game.**
  - Today `Guard::check_point` (`guard.rs:497-523`) refuses a point whose top window is not in the approved scope, or allows it as if the overlay were the target. A topmost ImGui overlay would steal clicks or make `raise_under_points` raise the overlay.
  - `window_at_input` returns the window that would receive input after skipping click-through (`WS_EX_TRANSPARENT`, layered, no-activate) windows. `check_point`, `snapshot_points`, and `raise_under_points` use it; the underlying game window must be approved and contain the point. A click-through overlay does not need to be in `approvals` for input to pass through it.
  - `pick_window` (`guard.rs:196-215`) excludes pass-through windows unless the model names the overlay explicitly, so a screenshot with no window name still means the game. Approving the overlay process (`--process`, or `open_app` auto-approval at `desktop.rs:1778`) allows `screenshot {window:"<overlay title>"}` and OCR of its number.
  - Keyboard actions keep `WS_EX_NOACTIVATE` overlays from taking foreground. If foreground is a pass-through overlay, `check_keyboard_target_in` (`guard.rs:547-576`) and `perform` (`:590-628`) treat it as non-stealing when it is `WS_EX_NOACTIVATE`; otherwise they return `Refused("overlay steals focus; make it WS_EX_NOACTIVATE or hide it before input")`.
  - Captures: `mask_unapproved` (`guard.rs:291-330`) must not mask an approved overlay when the screen fallback is used; `PrintWindow` of the game excludes a separate overlay, so capture the overlay window explicitly (with screen fallback) or approve full desktop for composed game+overlay. Tests cover both paths.
- **Check memo.** Numeric checks are dynamic; bypass `checkmemo` for `makingrest-wb verify` via the additive supervisor branch so a prior pass cannot hide a regression.

**Acceptance test**

1. Build the fixture external cheat with clang from a blank `PATH`; launch it; it reads the fixture's value; overlay shows the expected number; `verify number` passes via the UI-tree path and, with an ImGui-only overlay, via OCR with two matching reads.
2. Give the overlay a 1.2 s delay; `settle` would return early, but the 100 ms numeric poll catches the change. Animate/briefly show a wrong number; `verify number` fails, writes back/reverts the target, and re-reads the original value.
3. Approve the game and overlay processes; a click-through topmost overlay does not block `click` on the game, `raise_under_points` does not raise the overlay, and a keyboard overlay that takes focus returns the typed refusal.
4. Build and launch internal DLL + loader; the loader (not the harness) injects; verify reads the overlay number. Check that a second identical check does not reuse a stale `checkmemo` verdict.

**Depends on:** phases 1-3 and 7-9 for remote launch; phase 4/5 not required for the basic path.

**Blockers:** building with clang on a clean machine needs the bundled sysroot; fullscreen-exclusive games can hide external overlays and break focus/capture; ImGui has no UI Automation tree so OCR/judge is required; unsigned code injection may be blocked by anti-cheat; checkmemo needs an additive supervisor edit.

**If abandoned halfway:** existing `open_app` and `desktop` tools still work for local apps; no overlay guard changes need land until the run needs them. If the build helper exists but launch/verify does not, model can still use `open_app` manually and inspect screenshots. `checkmemo` bypass can be dropped with no migration.

## Phase 11 — Modes

**Files to change**

- `crates/makingrest-wbcore/src/mode.rs`, `prompt.rs` — final mode guidance for `external`, `internal`, `dma`; default `external`.
- `crates/makingrest-core/src/supervisor.rs:1757-1761` — call `wbcore::prompt`; `:149-210` field already added in phase 2.
- `crates/makingrest-cli/src/main.rs:238-351`, `:354-404`, `:1444-1473`, `:2120-2128` — extend phase 2's flag with `--mode` and a resume override; `re_cmd::wanted` pattern at `re_cmd.rs:146-156` for explicit flag wins.
- `crates/makingrest-models/src/config.rs:19-45` — `[workbench] mode`, `enabled`.
- `crates/makingrest-app/src/backend.rs:175-302` — `StartRequest.mode` -> `--mode`; complete the phase 9 Mode picker for `external`/`internal`/`dma` in `ui/src/views/new-run.ts`, `views/settings.ts`, and `ui/src/api.ts`, with the default setting.
- `crates/makingrest-app/src/defaults.rs:18-67`, `:142-181`, `:332-338` — read/write mode and keep non-Settings `[workbench]` keys.

**Files to add**

- `crates/makingrest-wbcore/tests/mode_prompt.rs`; `crates/makingrest-workbench/src/cmd/mode.rs` (`mode show`).
- UI type additions only; no new native tool.

**Existing code to reuse**

- `re_profile.rs:16-31` short, byte-stable prompt pattern; `re_cmd::wanted` `re_cmd.rs:146-156` for flag-vs-config precedence; `Settings`/`Defaults` patterns in `defaults.rs` and `settings.ts`.

**Design**

- `Mode` is an additive `WorkbenchSettings` field, persisted in `SupervisorSettings` and serialized in tasks.json. Old runs deserialize `None` and get no guidance; non-workbench runs remain byte-identical.
- Mode guidance is short (under ~500 tokens), append-only, and stable across a run for prompt caching:
  - all modes: use `$env:MAKINGREST_WB`, never inject from the harness, save facts with source, check `db brief`, use CE bridge;
  - external: process/driver/CE read roots, EXE build, optional separate overlay;
  - internal: DLL + loader, loader owns injection, overlay belongs to the cheat;
  - dma: MemProcFS root, agent screen/input/launch, or capture-card + HID fallback; target is the paired machine.
- Mode changes guidance and which tool commands are emphasized. It never changes memory schema, engine/anti-cheat axes, or tool registration.
- CLI `--mode` wins over `[workbench] mode`; `--no-workbench` turns guidance off for a run. App Mode dropdown sends the same flag. `resume` keeps the stored mode unless explicitly overridden.
- Unsupported combinations return typed `ModeUnavailable { mode, reason, fix }` (for example internal without a loader scaffold, or DMA without a root/agent).

**Acceptance test**

1. Snapshot tests produce distinct, under-budget prompts for the three modes, with no title names; two consecutive requests in a run see the same prompt.
2. CLI `--mode internal` overrides `[workbench] mode = "external"`; app StartRequest produces the matching `--mode`; resume preserves the stored mode; an old settings JSON without `workbench` still loads.
3. Selecting DMA with no agent shows `ModeUnavailable` with a fix pointing to the Agent panel; selecting external remains default.
4. No `re_*` or tool schema changes; `makingrest-tools` tests are untouched.

**Depends on:** phases 2, 7-10 (guidance names features that exist or types the failure).

**Blockers:** prompt length/caching; avoiding duplicated guidance with existing `re_profile`; UI state persistence with `deny_unknown_fields`; mode wording must not imply the harness injects.

**If abandoned halfway:** `WorkbenchSettings` keeps `mode = external` and guidance already works; internal/dma options can be hidden in UI and rejected with `ModeUnavailable`. No schema migration needed.

## Phase 12 — DMA

**Files to change**

- `crates/makingrest-workbench/src/cmd/{mem.rs,launch.rs,verify.rs}` — select `dma` root for reads/launch/verification.
- `crates/makingrest-cli/src/desktop_cmd.rs:134-181` — choose RemoteDesktop (agent) or CaptureCardDesktop (fallback) when mode is DMA; `main.rs:1529-1537`, `:2097-2104` pass mode/config.
- `crates/makingrest-models/src/config.rs:19-45` — add `[dma]` (`memprocfs_root` used by the harness helper, optional `target_memprocfs_root` used by a paired-launched cheat, `device`, `transport = "agent"|"card_hid"`, `launch = "paired"|"host"`, `capture_device`, `hid_port`).
- `payload/pins.toml` / `scripts/build-payload.ps1` — stage MemProcFS, LeechCore, DMALibrary, Dokany, DMA templates.
- `crates/makingrest-target/src/probes/capture.rs` — capture-card enumeration; `crates/makingrest-dma/src/probe.rs` — card identifiers.

**Files to add**

- `crates/makingrest-dma/{Cargo.toml,src/lib.rs,src/memprocfs.rs,src/vmm_api.rs,src/probe.rs,src/capture_card.rs,src/hid.rs,src/desktop.rs,tests/root.rs}`.
- `payload/templates/dma/` (already added in phase 10; fill with DMALibrary scaffold).
- Hardware-gated tests marked `#[ignore]`; synthetic MemProcFS fixture for CI.

**Existing code to reuse**

- `Desktop` trait and `Guard`; `Frame`/OCR; UI capture patterns `control/windows/capture.rs`; input mapping `control/windows/input.rs`; `DesktopSession::new`/`open_with` `desktop_cmd.rs:148-181`; agent client/protocol phases 7-9; `DmaRoot` error type in `wbcore`.

**Design**

- `MemProcFsRoot` is configured by `[dma] memprocfs_root` (for example `M:\`). It reads the mounted MemProcFS virtual files (`pid\<pid>\memory.pmem`, module/map files; exact VFS paths confirmed against the mounted version at implementation — `INFERRED`) or calls `vmm.dll` with the same device for metadata/reads. The mount is the default read root; if Dokany/mount is unavailable, typed `MountUnavailable { root, fix }` and `vmm.dll` API fallback. A card fixture directory can mimic the mount for tests.
- `CardInfo` probe loads bundled `leechcore.dll` and calls the card/device query to get card id, model, firmware, transport, and writable capability. No PATH; missing card/driver is a typed `CardMissing`/`DriverMissing`, not a crash. DMA write capability is reported; `MemoryAccess::write` returns `DmaReadOnly { card }` when false.
- `DMALibrary` is mainly for the produced cheat scaffold (`payload/templates/dma/`); the harness uses MemProcFS/LeechCore directly. The model compiles the scaffold with the bundled C++ toolchain and DMALibrary headers/libs.
- **Agent primary:** in `[dma] transport = "agent"`, screen/input/launch go to `RemoteDesktop`; `makingrest-wb launch` stages and launches on the paired game machine with agent approval. With `launch = "paired"` (default), the artifact's `cheat.toml` carries `target_memprocfs_root` so the produced cheat opens the card's root on that machine; the harness helper reads `memprocfs_root` (the same local mount, or a mounted share visible to it). With `launch = "host"`, card, MemProcFS, helper, and cheat are on the analysis host. A path that is not readable from the side that needs it returns `MountUnavailable { root, side, fix }`.
- **Fallback capture card + Arduino HID:** when the user refuses the agent, `CaptureCardDesktop` implements `Desktop`: one synthetic monitor/game window backed by the capture device frame, `capture` grabs a frame, `perform` sends absolute mouse/keyboard HID reports over the configured COM port, `read_text` runs local OCR, `focus` is a no-op, `ui_tree` returns `Unsupported`, `identify` flashes a synthetic number or is `Unsupported`, and `open_app`/launch returns `LaunchUnsupported { fix: "game must be started by hand" }`. Typed failures `CaptureCardMissing`, `HidDeviceMissing`, `HidWriteFailed`, `CaptureFrameTimeout`. No agent is required.
- **Fullscreen-exclusive:** capture-card HDMI capture is unaffected, but agent DXGI desktop duplication can return black in true exclusive fullscreen, and topmost overlays may not show. `target probe` reports `FullscreenExclusiveLikely`; typed `CaptureBlackOrExclusive { fix: "use borderless/windowed or capture card" }` when frames are black.

**Acceptance test**

1. With a synthetic MemProcFS root fixture, `mem read --root dma` returns the known value, `regions`/`modules` parse, and out-of-range read returns typed `DmaReadFailed`.
2. On CI without hardware, `makingrest-wb dma probe --json` returns `CardMissing { fix }` (exit 0 report), never a panic; with a fake LeechCore fixture, it reports card id/model/can_write.
3. With `[dma] transport = "agent"` and a paired agent, launch stages the cheat and screen/input/verify use `RemoteDesktop`; with `transport = "card_hid"` and a fake capture/HID loopback, `CaptureCardDesktop` captures frames, sends HID reports, and needs no agent; `launch` returns the typed manual-launch fix.
4. Manual hardware gate: MemProcFS mount path, card read/write, game launch on paired machine, agent capture/input, 1080p/1440p/4K frame sizes, and a true-fullscreen run recorded.

**Depends on:** phases 2-4, 7-9, 11.

**Blockers:** hardware/driver availability; MemProcFS mount requires Dokany + elevation; DMA card write permission; IOMMU/anti-cheat DMA detection; fullscreen-exclusive capture/focus; capture-card/Arduino hardware not in CI; no second machine in CI (fake/loopback only).

**If abandoned halfway:** external/internal/agent modes remain fully usable; DMA commands return `DmaUnavailable { reason: "card/mount not configured", fix }`. The capture-card/HID backend is isolated and can ship even if the card path is unfinished; non-DMA runs never instantiate it.

## Phase 13 — Static

**Files to change**

- `crates/makingrest-workbench/src/main.rs` — register `static` and `trace-writer` (if not in phase 2).
- `payload/pins.toml` / `scripts/build-payload.ps1` — stage Ghidra headless, JDK (phase 1), x64dbg, Detect It Easy, LIEF, capstone, and `payload/ghidra_scripts/makingrest/`.
- `crates/makingrest-bindb` — add signature/address/struct upserts and query by module+RVA/name.
- `crates/makingrest-wbcore/src/prompt.rs` — mention static commands and the "static before dynamic trace" rule.
- `crates/makingrest-core/src/supervisor.rs` — no change; static runs through shell.

**Files to add**

- `crates/makingrest-static/{Cargo.toml,src/lib.rs,src/pe.rs,src/die.rs,src/disasm.rs,src/ghidra.rs,src/x64dbg.rs,src/signature.rs,src/xref.rs,src/trace.rs}`.
- `payload/ghidra_scripts/makingrest/{ExportFunction.java,ExportXrefs.java,ExportSignatures.java}` (or Ghidra-supported scripts pinned with the payload).
- `crates/makingrest-static/tests/static_fixture.rs`, `fixtures/pe/mini.dll` (built deterministically or checked in with source).

**Existing code to reuse**

- `makingrest-re/probe.rs` for PE inspection patterns (file-only); `crates/makingrest-re/src/backends.rs:204-207` (`is_ghidra`) and `setup.rs` for Ghidra layout; `makingrest-re/router.rs` for large-output spill/handle behavior.
- Ghidra bundled path `support\analyzeHeadless.bat <project> <name> -import ... -postScript ...`; `x64dbg.exe`/script file; `diec.exe`; LIEF/capstone linked static.

**Design**

- `static inspect`: PE headers/sections/imports/exports/hash, DIE output (`diec.exe <file> -j`), and basic compiler/packer clues. No machine-code execution, no target attach.
- `static disasm --binary <path> --module <name> --rva <hex> --len <n>` uses capstone; returns bytes, decoded instructions, address refs, and module/RVA.
- `static decompile --binary <path> --module <name> --rva <hex>` runs Ghidra headless with the bundled JDK; caches analysis by binary SHA-256 under `%LOCALAPPDATA%\MakingRest\cache\ghidra\<hash>`; exports pseudo-C, callees, callers, and xrefs to JSON. Ghidra timeout/error returns `GhidraFailed { exit, log_path, fix }`; no function at RVA returns `NoFunctionAtRva`.
- `static xrefs --binary ... --to module+rva|name`: Ghidra reference export; returns callers/data refs as module+RVA with source. `x64dbg` is an optional debugger/database fallback, not required for offline xrefs.
- `static sig make --at <module+rva> --len <n>`: read bytes through the binary file (not live memory), wildcard relocation-sensitive bytes, verify uniqueness in the module, and store `Signature { bytes, mask, module_hint, anchor_rva, binary_id }` in bindb with `Source::StaticTool`. `static sig find --module <name> --pattern <aob>` scans the live module through CE/access and returns all matches; 0 -> `SignatureNotFound`, >1 -> `SignatureAmbiguous { matches }`.
- `static trace-writer` (if not already provided by phase 2): CE hardware watchpoint primary, x64dbg debugger fallback; if neither can attach, use static xrefs from the target address and return `TraceDegraded { reason, xrefs }`. Never code-patch or inject.
- `static inspect/decompile/xrefs/sig` do not attach to the game at all; `sig find` and trace do. Results are stored in bindb with exact tool version and command in provenance.
- Frida remains bundled for the produced cheat or an explicit model command; the default static path uses Ghidra/x64dbg/capstone/LIEF/DIE.

**Acceptance test**

1. Fixture PE with known sections/imports: `static inspect` matches the expected PE facts and DIE label; `static disasm` decodes a known instruction sequence byte-for-byte.
2. `static decompile` on the fixture returns the known function name/body/xref (Ghidra installed in the payload CI job; unit test uses a golden Ghidra export if Ghidra is unavailable).
3. `static sig make` at a fixture function stores a unique signature; `sig find` resolves it in the live fixture to the same RVA; an ambiguous pattern returns `SignatureAmbiguous { matches }`.
4. `static xrefs` finds the fixture caller; malformed RVA returns typed `NoFunctionAtRva`; all commands work with an empty `PATH`.

**Depends on:** phases 1-3 (bindb), phase 5 not required but shares DB; phase 2 for live `sig find`/trace.

**Blockers:** Ghidra headless is slow and memory-hungry on large binaries; signatures can be ambiguous or invalidated by obfuscation; x64dbg/CE debugger attach may trip anti-cheat; no Ghidra run on Linux CI unless payload cache is available.

**If abandoned halfway:** runtime reads, CE, engine dumps, and agent modes remain; static commands return `StaticUnavailable { tool, fix }`. Signatures not written never affect sessions; bindb can carry extra unused tables.

## Phase 14 — Patch Survival

**Files to change**

- `crates/makingrest-bindb/src/{schema.rs,facts.rs,store.rs}` — add `stale_after`/`superseded_by`/`carried_from` provenance fields or revisions (additive schema migration).
- `crates/makingrest-workbench/src/main.rs` — register `db carry`/`db stale`.
- `crates/makingrest-static/src/signature.rs` — scan a new binary/module with existing signatures; report uniqueness.
- `crates/makingrest-dump/src/model.rs` — class/field diff between two dumps.
- `crates/makingrest-workbench/src/cmd/mem.rs` — detect when the session's module hash differs from the disk/loaded binary.

**Files to add**

- `crates/makingrest-bindb/src/survival.rs`, `src/diff.rs`.
- `crates/makingrest-workbench/src/cmd/carry.rs`.
- `fixtures/bin/v1/{game.dll,game.pdb?}` and `fixtures/bin/v2/` with a shifted function/layout (source checked in so fixture can be rebuilt).

**Existing code to reuse**

- `ReStatus`/`ReFact` patterns `makingrest-memory/src/re_evidence.rs:89-137`, `normalize_key`; `makingrest-re/src/crash.rs`/`crashlogs.rs` module+RVA normalization; bindb facts and provenance; phase 13 signature scan; phase 5 engine diff model.

**Design**

- `makingrest-wb db carry --from <old_hash> --to <new_binary>`:
  1. Load the old binary's facts, signatures, structs, and sources.
  2. Re-run each signature against the new binary (wildcard AOB scan); a unique match creates a carried address with provenance `carried_from:<old_hash>` and status `inferred` until a runtime read verifies it. Ambiguous matches are reported, not guessed; missing matches mark the old fact `stale` with a reason.
  3. If a new engine dump exists, map classes/fields by name/type/size; unchanged offsets become `observed` under the dump source; changed sizes/offsets are flagged for review.
  4. Write a new `binaries` row for the new hash; old facts remain under the old hash and are never deleted.
- `db stale --binary <new_hash>` lists facts carried only by inference and needs runtime confirmation. `mem` refuses to resolve an old `ModuleRva` when the loaded module hash differs from the session's binary hash, returning `BinaryChanged { old, new, fix: "run makingrest-wb db carry" }`.
- Runtime patch check: compare the loaded module bytes/hash (or image size/timestamp) against the on-disk binary hash during session attach; if changed, mark all module-relative facts unverified until revalidated.
- Typed results: `CarryReport { carried, ambiguous, changed_type, stale, new }`; `CarryError::{NoOldFacts, InvalidPattern, TargetHashSame}`.

**Acceptance test**

1. Rebuild fixture v2 with a function shifted by padding; `db carry` finds the signature uniquely, updates RVA, preserves both old and new facts, and `sig find` resolves in v2.
2. Make a duplicate signature fixture; carry reports `ambiguous` and does not choose one; an old `mem read --session` returns `BinaryChanged` until carry is run.
3. Dump diff maps an unchanged class/field by name and flags a type/size change; old facts remain queryable under the old hash with their original sources.
4. A v2 crash or runtime confirmation upgrades a carried fact to `confirmed` with the new source.

**Depends on:** phases 3, 5, 13.

**Blockers:** obfuscation/repacking can invalidate all signatures; game updates may rewrite engine layouts; no real title patch fixture in CI; runtime module hash can be expensive for huge modules.

**If abandoned halfway:** sessions keyed by the old hash still work until the game updates; new hashes start with empty knowledge. `db stale` can be absent with a typed `KnowledgeStale` warning when `BinaryChanged` is detected. No runtime reading breaks if carry is never run.

## Phase 15 — Knowledge

**Files to change**

- `crates/makingrest-bindb/src/{facts.rs,store.rs}` — finalize query/brief/export/import APIs; ensure every write carries `Provenance`.
- `crates/makingrest-workbench/src/main.rs` — register `db brief|find|explain|export|import|stats`.
- `crates/makingrest-wbcore/src/prompt.rs` — add "start with `db brief`; save every address, signature, struct, and field with its source; explain before trusting."
- `crates/makingrest-workbench/src/cmd/{mem,dump,static,goal,session}.rs` — ensure every successful discovery writes a fact with tool/version/command/session/source; no direct print-only discoveries.

**Files to add**

- `crates/makingrest-bindb/src/{brief.rs,export.rs,query.rs,stats.rs}`, `tests/knowledge.rs`.
- `crates/makingrest-workbench/src/cmd/db.rs`.

**Existing code to reuse**

- `makingrest-memory/src/re_evidence.rs:173-187` compact fact line rendering and `:605-625` ordering; `makingrest-memory/src/briefing.rs`/`retrieve.rs` token-budget patterns; `makingrest-re/src/spill.rs` for handle/large-result ideas; `makingrest-memory/src/redact.rs` if path redaction is desired. No writes to `makingrest-memory` are required.

**Design**

- `db brief --binary <hash|path> --goal <text> [--max-bytes 6000]`: renders a compact, prioritized brief (confirmed+runtime-confirmed fields first, then observed, then inferred, refuted last), grouped by struct/module, with source markers and stale flags. It matches goal tokens against class/field/symbol names and reuses prior `FieldBinding`s. Unknown binary returns `Known: none` with exit 0.
- `db find --kind <address|signature|struct|field|finding> --query <text>`: structured search; `db explain <fact-id>` prints every revision and source (tool/version/command/run/session/evidence, timestamps, status). Conflicting values coexist as revisions; a later `confirmed` can supersede an `inferred` only with a recorded source.
- `db export --format jsonl|md --out ...` and `db import --file ...`: round-trip facts, revisions, and provenance. Imports never silently overwrite; add new revisions and mark conflicts.
- `db stats`: counts by binary/engine/anti-cheat/kind, stale facts, and DB size. The binary DB is the authoritative workbench knowledge store; existing `re_facts` in `makingrest-memory` remains untouched. A one-way export command may copy `re_facts` for migration later, but no memory-schema change is made.
- Every phase writes facts: runtime reads (phase 2), session targets/probes (3), engine dumps (5), goal bindings (6), static signatures/xrefs (13), carry results (14). All have `source` and `confidence`; a fact without source is rejected by the API, not inferred from a printout.
- Compaction/resume: the DB lives outside the conversation and survives compaction; the prompt tells the model to call `db brief` again after a resume. The workbench can also write `<run_dir>\workbench\brief.md` for local inspection, but the model reads it through `db brief` (since file tools are workdir-scoped).
- No title specificity in queries or rendering: binary hash selects the facts.

**Acceptance test**

1. After phases 2-14 exercises, every stored fact has at least one `fact_source`; `explain` shows the command/tool/run; a conflicting write adds a revision and does not erase the old one.
2. `db brief` for the fixture binary stays under the requested byte budget, puts confirmed/goal-matching fields ahead of inferred/refuted, and shows stale flags after a carried update.
3. Export then import into a fresh DB reproduces hashes, revisions, and `explain` output; unknown binary returns empty brief with exit 0; no `makingrest-memory` database file is modified.
4. Prompt check confirms the model is instructed to call `db brief` and record sources; no title string appears in Rust.

**Depends on:** phases 2-3, 5-6, 13-14 (all knowledge producers).

**Blockers:** schema migrations and long-term DB growth; deduping renamed classes/fields; provenance commands may contain sensitive paths; concurrent run writes need SQLite WAL/busy timeout; a corrupt DB must fail typed, not lose sessions.

**If abandoned halfway:** facts are still written to the DB by earlier phases; only `brief/find/explain/export` are missing. The prompt can omit the `db brief` instruction with no panic; raw memory/static commands remain usable. If the schema version is newer than the binary, commands return `DbSchemaTooNew { found, supported }`.

---

## 6. Blast Radius and Abandonment Summary

- **Frozen:** `makingrest-tools` has no edits in any phase; no new tool specs; helper commands go through `shell`.
- **Core additive/flagged changes only:** `SupervisorSettings.workbench` (`supervisor.rs:149-210`), prompt append (`:1757-1761`), checkmemo bypass for dynamic verification (`:4597-4614`), and `makingrest-cli` env/flag wiring. `stuck.rs`, ledger, `eventlog.rs`, `replay.rs`, and `makingrest-memory` schema are untouched.
- **Control additive changes:** defaulted `Desktop` methods for input-aware hit testing in phase 10; existing implementors and `FakeDesktop` remain valid. `Desktop` launch/kill remain absent from the trait; the agent protocol and helper handle them.
- **Config additive only:** `[workbench]`, `[cheat_engine]`, `[remote]`, `[dma]`; every key is optional. If a phase is abandoned after release, keep its section structs so `deny_unknown_fields` (`config.rs:19-45`) continues to parse existing files.
- **New crates per phase:** payload/wbcore/workbench, access, bindb, target, dump, remote, dma, static. A phase can be dropped by removing its subcommand registration/dependency; earlier phases do not reference later types except through optional fields and typed failures.
- **Installer/payload changes are gated:** `build-installer.ps1` can add payload staging and signing as separate steps; reverting the resource mapping leaves the existing installer layout intact.
- **Every phase leaves the suite green:** existing `cargo fmt/clippy/build/test`, installer job, and `FakeDesktop`/memory tests are the regression gate; new tests are additive and skip OS/hardware tests when unavailable.

## 7. Blockers (Consolidated)

1. **Stealth Cheat Engine and kernel anti-cheat.** Mandatory CE must not prevent protected titles from launching. Renaming process/window/pipe is solvable; renaming a signed `dbk64.sys` does not change its hash, and handle scanners can see an external reader. Rebuilding and signing the driver, or a short-lived CE lifecycle, is required. This is the largest risk.
2. **Driver to ship or acquire.** The harness authors no new kernel driver; it acquires the CE DBK driver or a configured read/write driver. Installing/loading needs admin, and the driver can be detected by name/hash. Process-handle fallback is always available but fails on protected processes.
3. **DMA write permission.** Card/firmware and MemProcFS may be read-only. `CardInfo.can_write` is probed; `MemoryAccess::write` returns `DmaReadOnly`. Revert-on-mismatch falls back to an input action; if both fail, the run ends with `RevertFailed`.
4. **Payload size ceiling.** A ~1.4–1.6 GB installer and ~4 GB unpack with Ghidra/JDK/REA/LLVM is heavy. Trim LLVM and Ghidra first; the bundled x64 sysroot is still required for a clean-machine clang build.
5. **Agent unsigned at first.** Acceptable with explicit version/hash display and SmartScreen guidance; signing is done separately via `MAKINGREST_SIGN_COMMAND` before manifest hashing. Firewall add/remove needs one UAC prompt even though the agent runs without admin.
6. **Fullscreen-exclusive focus.** A topmost click-through overlay can be hidden or can steal focus, DXGI duplication may return black frames, and focusing the game can minimize or fail. The guard needs pass-through handling; the agent/DMA path needs a fullscreen probe and borderless/capture-card fallback.
7. **No second machine or hardware in CI.** Agent tests use loopback with `FakeDesktop`; MemProcFS/DMA tests use a synthetic mount/fake LeechCore; real card, capture card, Arduino, and protected-title behavior remain manual gates.
8. **LLVM/sysroot and CE build toolchains.** Pinned upstream installers do not make a clean, offline build or a stealth CE build by themselves; CI needs pinned payload staging and a CE build step.

## 8. Three Smallest First Steps and the Single Largest Risk

**Three smallest first steps**

1. Add `crates/makingrest-payload` plus `payload/pins.toml`, `scripts/build-payload.ps1`, and the manifest resource mapping in `tauri.installer.conf.json`; prove lazy verification and install-root resolution with a temp payload and empty `PATH`.
2. Build the stealth CE bridge spike: hidden `makingrest-ce.exe --bridge` plus `makingrest-wb mem read --pid --module --rva --type u32` against the fixture process; prove the value reads while no `Cheat Engine` process/window name is visible and no PATH is used.
3. Add the additive `[workbench]` config and `SupervisorSettings.workbench` field with `Mode::External` guidance in `makingrest-wbcore`, set `MAKINGREST_ROOT`/`MAKINGREST_WB` before run start, and prove old serialized settings still deserialize with no prompt change.

**Single largest risk**

Stealth Cheat Engine: Cheat Engine is mandatory and the harness depends on it, but a protected title can still detect its hidden process, handles, debugger attach, or DBK driver. If the stealth fork cannot pass a real anti-cheat title with CE open, the core scanner/read path fails for that title regardless of how well the memory, dump, agent, and build layers work. Test the CE fork against the fixture probe first and a representative protected title before building higher layers on it.
