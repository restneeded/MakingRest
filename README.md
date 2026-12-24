# MakingRest

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.svg">
  <img src="docs/assets/banner-light.svg" alt="MakingRest. Works toward a goal on its own, sees the screen, and drives the desktop." width="1280">
</picture>

MakingRest is an open source agent runtime with a built-in game-cheat workbench. It works toward a goal on its own, sees the screen, drives the desktop on Windows, and checks its own work.

`makingrest run` gives a model a goal, a shell, and file tools, and writes every step to an event log on disk. A goal can carry checks, such as `--verify "cargo test"`, and the run only ends as done when they pass, whatever the model claims. What happened goes into a local memory that later runs are briefed from: failures, the fixes that worked, mistakes the model admitted, and facts about the project. A stuck run climbs an escalation ladder instead of looping, long runs compact their context, and a killed run continues with `makingrest resume`. It works with models from OpenRouter, OrcaRouter, Silk Compute, Venice, UncensuredAI, Azure OpenAI, xAI, Groq, Together, DeepSeek, Mistral, and any OpenAI compatible server, including local ones such as Ollama and LM Studio, plus a scripted fake model for tests. Config-defined providers can still use the Anthropic and Gemini wire adapters. On Windows a run can see the windows you approve with `--window` or `--process`, read their UI Automation tree with the state of each control, and with `--allow-control` click, hover, scroll, and type in them and nowhere else. It can zoom into part of a screenshot, wait for a window to stop changing, and focus a window without clicking it. Anything aimed outside is refused and logged, Ctrl+Alt+Backspace stops the run, and visual checks compare a screenshot with a reference image, ask a model whether it shows what the goal describes, or both. See [docs/usage.md](docs/usage.md) for how to use it.

Version 1.0 adds the game-cheat workbench: a bundled payload of reverse-engineering and cheat tools, external, internal, and DMA modes, a paired LAN agent for the game machine, a binary knowledge database, static analysis, and build, launch, and numeric-verify commands that the model calls through the existing shell tool. How to use it is in [docs/usage.md](docs/usage.md), and the bundle details are in [docs/bundle.md](docs/bundle.md).

Version 1.1 adds the desktop overlay menu builder, the Settings readiness checks, and the DMA helper connection flow. Cheat mode and menu template are chosen below the visual goal on New run; saved templates can be dragged, resized, and compiled into the overlay by `makingrest-wb build`.

Version 1.2 removes the OpenAI, Anthropic, and Google Gemini built-in provider presets (their wire adapters remain available as config-defined providers), adds an AI helper inside the menu builder that drafts or edits a template from a description, and adds a first-run welcome tour covering the harness, the remaining provider choices, and the game-cheat workbench.

Version 1.3 reworks memory around cheat making and rebuilds the desktop Memory tab. Games, target versions, unified target facts from `binary.db` and RE findings, recipes, crashes, and game-scoped lessons sit behind one read model. A deterministic game brief is injected at run start or when a target is detected, `memory_search` returns game facts first, and New run gains a Game selector with a matching `--game` flag. The Memory page has **Games / Notes / Runs / Review**, and the CLI gains `memory games|game|brief|stale|search|note`. See [docs/cheat-memory.md](docs/cheat-memory.md).

Version 1.6.0 canonicalizes game memory around install roots, merges duplicate profiles with aliases, tracks launcher and module versions independently, adds separate read-only game-folder and current-run access shared by planners and executors, heals generic game-profile names from install paths, reduces readiness, memory, event-log, image, and dependency overhead, and fixes correctness issues across runs, planner workbench access, binary knowledge, workbench memory, analysis, DMA, and release builds. All nine `re_*` tools keep stable native and managed schemas while the `workbench` helper follows the run profile. REA, bundled Node.js, unused native library payloads, and GUI/debug-only payloads remain removed.

Version 1.6.1 completes canonical install identity for nested game modules, tracks current targets independently by module and architecture, adds six-step read-only setup probes for planners, and recovers malformed task stores from verified backups and event logs without losing run contracts or settings. Long goals in the run header collapse to a two-line preview with the full prompt available on demand.

Version 2.0.0 runs executor handoffs in the background, requires evidence for verified finishes, keeps whole-run budgets across resumes, and lets a run select its game folder in the app. The menu builder gains keybinds, button actions, persistent state, advanced widgets, grouped editing, an interactive preview, and template checks before a build. Desktop control needs fewer round trips and maps capture and input correctly across multiple monitors, and the retired x64dbg backend is removed.

## How it works

This is the loop. On Windows all of it runs. On Linux everything runs except seeing and driving the desktop.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/loop-dark.svg">
  <img src="docs/assets/loop-light.svg" alt="A goal feeds the agent loop, which can see the screen, drive the desktop, or run a command, then check the work. If the check fails it keeps going. If it holds, it stops. The event log and memory sit beside the loop so a stopped run can continue." width="1280">
</picture>

You give it a goal and, when you can, a way to check that the goal is met. That check can be a command or a screenshot. The runtime takes a step: it looks at the screen, uses the mouse and keyboard, or runs a command. Then it checks the result. If the check fails, it keeps going. If every goal passes, it stops. Along the way it writes an event log so a run that gets killed can start again, and it writes down what did not work so it can avoid repeating the same mistake.

## Features

### Goal engine

The runtime keeps a task list until each goal's check has passed. A check is a command that must exit with status zero, or a screenshot compared with a description, a reference image, or both. Visual goals are first class, not an afterthought. A planner can read the project, selected game folder, workbench, and all nine analysis tools while executors do the hands-on work. Independent implementation pieces run in isolated parallel worktrees; six-step read-only probes handle session, helper, architecture, and compiler setup without report files or git initialization.

Runs keep their whole-run step and time budgets across resumes. The task store is integrity-checked before opening, clean backups use SQLite's online backup API, and a malformed database is preserved before recovery from a verified backup and the complete contracts and settings in run event logs.

### Perception and control

On Windows: screen capture of monitors and windows that stays correct across monitors and display scaling, a pixel comparison with a reference image, a judge model that looks at a screenshot and says whether a visual goal is met, the UI Automation tree with each control's state, and mouse, keyboard, and scrolling through `SendInput`, all behind a guard that keeps actions inside the approved windows. The guard moves the pointer to a point and checks what is under it again before it presses, so a window that pops up in between takes no click, and it reads the pointer position back so a click never lands somewhere other than where it was aimed. After an action the runtime waits for the window to stop changing instead of for a fixed time, so a quick click is not padded out and a slow app still gets the time it needs. A whole sequence of actions can go out in one call with `desktop_batch`, which is the difference between a form filled in one step and one step per field. Overlay windows marked click-through (`WS_EX_TRANSPARENT`) or no-activate (`WS_EX_NOACTIVATE`) pass input through to the approved game window. The agent runs as a normal user process, not as a Windows service, because a service cannot see or control the interactive desktop.

### Living memory

Memory corrects itself while it runs. When a command, test, check, or action fails or has no effect, the runtime writes it down right then, and when a later attempt works it links the fix to the failure. It also notices when the model says it was wrong, when an approach is reverted, when you correct it in a message, and when a fix or a passing check shows something worked. The model can add its own notes as it goes. Memory belongs to a project, found from the repository, and there is a global tier for what applies everywhere. A short project card with the commands, layout, conventions, and decisions of the project sits in the system message, and after that memory is shown only when something calls for it, within strict token budgets. A person can look after memory in the app or with `makingrest memory`: edit, pin, merge, move between scopes, retire, delete, export, and import.

Before a risky or repeated action the runtime looks up matching failures and lessons and shows them to the model, and afterwards it compares what happened with what memory said. Notes that keep being right gain confidence. Notes that reality contradicts lose it, get flagged, and are retired or replaced, with their history kept.

Three things keep a run from going round in circles. A ledger of everything the run has tried refuses an identical repeat once it has been tried twice without working, so the third attempt costs nothing instead of a step. When the run does get stuck, the runtime reads that ledger and names the shape of the loop, because each shape has a different way out: one action repeated, several differently worded attempts into the same failure, several actions that all changed nothing, or the same failure with nothing moving. And every record carries a second score next to confidence, measured from outcomes: whether showing it has actually helped, so advice with a track record outranks advice nobody has tried, which outranks advice that has misled.

At the end of a run the runtime writes down what it learned, so the next run starts higher up, and where it can see a change to the project that would help it writes a proposal for you to review. It never edits your files, changes a check, or lowers a threshold on its own. `makingrest debrief --run <id>` shows what it learned and what it suggests.

The store is a local SQLite file on the same machine. Game profiles are canonical per installation: launcher variants and nested modules merge with their old IDs and recipes intact, while current target versions remain independent by module and architecture. The design is in [docs/design/memory.md](docs/design/memory.md) and [docs/memory-v2.md](docs/memory-v2.md), the measured results are in [docs/memory-v2-results.md](docs/memory-v2-results.md), and cheat memory (games, target facts, crashes, the game brief, and the Memory page) is in [docs/cheat-memory.md](docs/cheat-memory.md).

### Game-cheat workbench

Version 1.0 adds a game-cheat workbench that runs through the same shell tool. A run can use the bundled `makingrest-wb` helper to inspect a live target, trace writers, import engine dumps, analyze binaries, and build, launch, and verify a cheat. The harness stays outside the game process; only a produced internal cheat's loader injects.

- **Bundled payload.** The installer ships every tool under `payload\` with a hash manifest (`payload\manifest.json`, schema 1). Lazy per-tool verification resolves paths from the install root, with no PATH lookup or runtime tool checks. The payload includes a stealth Cheat Engine 7.5 fork (`makingrest-ce.exe` with a renamed DBK driver bridge), Ghidra headless with a bundled JDK, dnSpyEx, Detect It Easy, LLVM clang/lld with a Windows x64 sysroot, Zircon, Il2CppDumper, UE4SS, Dumper-7, Frida, MemProcFS, LeechCore, DMALibrary, and Dokany. Engine and anti-cheat labels live in data files under `payload\data`, and title knowledge lives in the binary DB keyed by SHA-256.
- **Direct binary analysis.** Every run gets nine `re_*` tools on bundled tools alone: Ghidra headless with a persistent per-binary project cache, dnSpyEx C#/IL with a managed cache, capstone assembly and byte search, Detect It Easy summaries, local PE views, and local crash-dump analysis. Native and managed schemas stay stable while the profile-aware `workbench` helper follows the run's mode, game, menu, visual goal, and control choices. Tool-profile guidance rides through compaction and updates when auto-detection learns the engine. No Node.js or external agent runtime is needed.
- **Run cleanup.** The Runs page has **Clear runs** and each run (row and header) has **Delete**. They remove run folders, executor folders, and `goals.db` rows while `memory.db` and `binary.db` stay intact, and live runs are protected.
- **Three modes.** `external` (default) builds a separate cheat EXE; `internal` builds a DLL plus a loader the model writes; `dma` reads through MemProcFS and drives the game through the paired LAN agent. Set `[workbench] mode` in `config.toml`, override one run with `--mode external|internal|dma` (or the app's New run panel), and turn workbench guidance off with `--no-workbench`.
- **Read, trace, and analyze.** `makingrest-wb mem` reads and writes typed values, follows pointer chains, reads layouts, lists regions and modules, scans values, captures region snapshots, diffs them, and traces a writer through Cheat Engine's hardware watchpoint with a static-xref fallback. `dump` imports Zircon, Il2CppDumper, Mono/dnSpy, and Unreal outputs. `goal plan` ranks candidate fields against a goal (with optional snapshot-delta evidence) and `goal bind` records confirmed bindings. `static` inspects PE files, disassembles with capstone, resolves xrefs through Ghidra, and makes or finds AOB signatures. `db` stores every discovery as a fact with revisions and provenance, then renders a budgeted `brief`, searches, explains, exports and imports, reports stats, carries signatures and struct diffs across binary updates, and lists stale facts.
- **Build, launch, and verify.** `makingrest-wb build` compiles the templates in `payload\templates` with the bundled clang/lld/sysroot from a `cheat.toml`; `launch` starts the artifact locally or stages it through the agent; `verify number --expect` polls the target window (UI tree, OCR, or an overlay) every 100 ms until two consecutive matches and can revert a failed check with a memory write or key action. The supervisor bypasses its check memo for numeric verify commands so a stale pass cannot hide a regression.
- **Paired agent.** `makingrest-agent.exe` is a static-CRT, no-admin user process for the game PC. Its installer copies itself to `%LOCALAPPDATA%\MakingRest\Agent`, adds Startup and Start Menu shortcuts and an HKCU uninstall entry, optionally adds a private-profile firewall rule, shows a six-digit pairing code, and pairs over TLS 1.3 with pinned certificates and a shared-code check. After pairing it exposes the existing `Desktop` trait over the LAN behind an approval gate for input, focus, and launch, logs JSONL actions, and never reads memory. The app's DMA panel can copy the agent, check reachability, and pair, confirm, or unpair.
- **Menu builder, AI helper, and readiness.** The app's Menus page designs reusable overlay menu templates with drag-and-drop bricks and resize handles, and an AI helper tab can draft or edit a template from a description using the default model. New run pins the selected template to the run, and `makingrest-wb build` generates the overlay menu C++ from it. System checks workbench readiness and owns the DMA helper connection flow. First-run setup links directly to model keys and New Run.

### Compaction

When the run context reaches 256k tokens, the runtime compacts it automatically so a long run can keep going without dropping the goal or the important history. Memory is saved before the reset, and a short carry block brings back the run's scratch notes and the records that helped, so lessons survive compaction, a crash, and a resume.

### Windows installer

A per user installer for Windows that does not need admin rights, with the desktop app, the CLI, the helper, the workbench, the DMA agent, and the bundled payload. It is unsigned. Keys can be saved from the app or with `makingrest keys set`, and live in Windows Credential Manager.

## The desktop app

MakingRest has a Windows app as well as the CLI. Start a run from a goal, watch its steps, checks, screenshots, and memory notes as they happen, stop it, resume it, and browse what the runtime remembers. Long prompts stay collapsed in the run header so current activity remains visible. It reads the same files the CLI writes, and it starts runs through the CLI, so the two always agree. The per user installer needs no admin rights and puts `makingrest` on your PATH. See [the desktop app in usage.md](docs/usage.md#the-desktop-app).

![A finished run in the app: the planner's completed plan and steps on the left, including two background executors, and the Checks tab with its one passed check on the right](docs/assets/app-run.png)

| New run | Runs | Memory |
| --- | --- | --- |
| ![New run: one goal box, a work folder, and Start](docs/assets/app-new-run.png) | ![Runs](docs/assets/app-runs.png) | ![Memory](docs/assets/app-memory.png) |

| Menu builder | Settings, Model | Settings, Keys |
| --- | --- | --- |
| ![Menu builder](docs/assets/app-menu.png) | ![Model settings](docs/assets/app-settings.png) | ![Model keys saved in Windows Credential Manager](docs/assets/app-keys.png) |

## Building from source

You need a recent stable Rust toolchain. This repository pins `stable` in `rust-toolchain.toml`. On Windows you also need the Visual Studio 2022 C++ build tools. On Debian or Ubuntu, install a C toolchain with `sudo apt install build-essential`.

From the repository root:

```
cargo build --workspace
cargo test --workspace
cargo run -p makingrest-cli -- run --goal "Create a file named hello.txt containing the word hello" --model fake --workdir <folder>
```

These were run on Windows 11 with rustc 1.100.1, and CI runs the same build and tests on Windows and Linux. The last command uses the scripted fake model, so it needs no key. To use a real model, set its key and pass `--model <provider>:<model>`, for example `--model openrouter:minimax/minimax-m4` or `--model ollama:llama3.2`. [docs/providers.md](docs/providers.md) covers every provider and the config file.

To stage the bundled payload and build the Windows installers, run `scripts/build-installer.ps1`. It produces two deliverables in `target\installer-output`: `MakingRest_<version>_x64-setup.exe` (desktop app, CLI, workbench, and every bundled tool) and `MakingRest_DMA_Helper_<version>_x64-setup.exe` (the self-installing agent for the game PC). `scripts/build-payload.ps1` stages the payload, uses `scripts/build-sysroot.ps1` to collect the Windows SDK and MSVC headers/libraries for the bundled clang, and writes the hash manifest. `scripts/build-cheat-engine.ps1` fetches the pinned Cheat Engine source, applies the MakingRest patch, and builds the stealth fork (it needs Lazarus/FPC). Real DMA hardware, a live protected game, and the patched Cheat Engine driver remain manual release gates; CI covers them with synthetic MemProcFS fixtures, loopback agent tests, and a synthetic PE fixture.

## Repository layout

The code is a Rust workspace under `crates`.

* `makingrest-core` holds the JSONL event log, the state folder and run ids, the agent loop, the supervisor, the desktop tools the model sees, and the model backed visual judge.
* `makingrest-goal` holds goals, checks (command or visual), and the test for when every goal has passed.
* `makingrest-memory` holds the record types, the confidence rule, the store and cross check traits, the local SQLite store, the per run attempt ledger that stops loops, the loop pattern reader, the feedback score, and the end of run debrief.
* `makingrest-perception` holds frames and PNG reading and writing, the screen hash, the pixel comparison, and visual checks with their judges, including one that replays recorded verdicts.
* `makingrest-control` holds the `Desktop` trait, the Windows backend (capture, UI Automation, `SendInput`), the guard that keeps actions in approved windows, the stop hotkey, and an in memory desktop for tests.
* `makingrest-app` is the desktop app: a Tauri 2 window with a small TypeScript front end in `ui`, the NSIS installer settings and hooks in `installer`, and `scripts/build-installer.ps1` to build it. New Run keeps advanced setup collapsed, Menus edits overlay templates, and System owns readiness and the DMA helper connection.
* `makingrest-helper` is the small window that the drive demo and the headed tests type into.
* `makingrest-cli` builds the `makingrest` program: `run`, `resume`, `accept`, `log`, `runs`, `memory`, `debrief`, `providers`, `say`, `status`, and the desktop commands `windows`, `capture`, `drive`, `verify-visual`, and `stop`. Runs can pass `--mode`, `--game`, and `--no-workbench`.
* `makingrest-re` provides the model-facing binary analysis tools through direct Ghidra, dnSpyEx, capstone, Detect It Easy, and local PE/minidump readers.
* `makingrest-workbench` builds `makingrest-wb`, the model-facing workbench helper: `payload`, `mem`, `ce`, `session`, `target`, `dump`, `goal`, `db`, `static`, `menu`, `build`, `launch`, `verify`, `agent`, `dma`, and `mode`.
* `makingrest-payload` resolves and lazily verifies the bundled tool manifest and install root.
* `makingrest-wbcore` holds the shared mode, settings, typed failure, taxonomy, address, session, and prompt types.
* `makingrest-bindb` is the SQLite binary knowledge database with facts, revisions, sources, briefs, queries, export/import, stats, and patch carry.
* `makingrest-access` reads and writes target memory through process, Cheat Engine bridge, driver, and DMA roots, and provides typed values, snapshots, diffs, and writer trace.
* `makingrest-target` runs process, architecture, anti-cheat, admin, capture, Cheat Engine, and agent probes.
* `makingrest-dump` imports Zircon, Il2CppDumper, Mono/dnSpy, and Unreal engine dumps into a normalized model.
* `makingrest-static` parses PE files, disassembles with capstone, resolves xrefs, makes and scans AOB signatures, and wraps Ghidra and Detect It Easy.
* `makingrest-remote` builds `makingrest-agent` and implements the paired LAN desktop: framed JSON over TLS 1.3, certificate pinning, SAS pairing, approval gates, staging, audit logs, installer, and uninstaller.
* `makingrest-dma` implements the MemProcFS read root and explicit hardware/capture probe failures.
* `makingrest-models` holds the model provider trait, the message and tool call types, adapters for OpenAI compatible servers, Anthropic, and Gemini, the provider registry and config file, model capabilities, and the scripted fake model.
* `makingrest-tools` holds the shell, read_file, write_file, edit_file, finish, web_search, and web_fetch tools.

`makingrest-core`, `makingrest-goal`, `makingrest-memory`, `makingrest-perception`, and `makingrest-control` hold the agent loop, checks, memory store, frame comparisons, and desktop guard described above.

How to run it is in `docs/usage.md`, and how to pick a model provider is in `docs/providers.md`. The memory design is in `docs/design/memory.md` and `docs/memory-v2.md`, with the measured results in `docs/memory-v2-results.md`. The workbench bundle is in `docs/bundle.md`, and the improvement plan and release gates are in `docs/plan.md`. Brand notes live in `docs/brand.md`. The README images are in `docs/assets`.

## License

Apache License 2.0. See LICENSE and NOTICE.

Made by [Rest](https://rest.ac)
