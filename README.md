# MakingRest

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.svg">
  <img src="docs/assets/banner-light.svg" alt="MakingRest. Works toward a goal on its own, sees the screen, and drives the desktop." width="1280">
</picture>

MakingRest is an open source agent runtime. It works toward a goal on its own, sees the screen, drives the desktop on Windows, and checks its own work.

`makingrest run` gives a model a goal, a shell, and file tools, and writes every step to an event log on disk. A goal can carry checks, such as `--verify "cargo test"`, and the run only ends as done when they pass, whatever the model claims. What happened goes into a local memory that later runs are briefed from: failures, the fixes that worked, mistakes the model admitted, and facts about the project. A stuck run climbs an escalation ladder instead of looping, long runs compact their context, and a killed run continues with `makingrest resume`. It works with models from OpenAI, Anthropic, Google Gemini, OpenRouter, Azure OpenAI, and any OpenAI compatible server, including local ones such as Ollama and LM Studio, plus a scripted fake model for tests. On Windows a run can see the windows you approve with `--window` or `--process`, read their UI Automation tree with the state of each control, and with `--allow-control` click, hover, scroll, and type in them and nowhere else. It can zoom into part of a screenshot, wait for a window to stop changing, and focus a window without clicking it. Anything aimed outside is refused and logged, Ctrl+Alt+Backspace stops the run, and visual checks compare a screenshot with a reference image, ask a model whether it shows what the goal describes, or both. See [docs/usage.md](docs/usage.md) for how to use it.

## How it works

This is the loop. On Windows all of it runs. On Linux everything runs except seeing and driving the desktop.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/loop-dark.svg">
  <img src="docs/assets/loop-light.svg" alt="A goal feeds the agent loop, which can see the screen, drive the desktop, or run a command, then check the work. If the check fails it keeps going. If it holds, it stops. The event log and memory sit beside the loop so a stopped run can continue." width="1280">
</picture>

You give it a goal and, when you can, a way to check that the goal is met. That check can be a command or a screenshot. The runtime takes a step: it looks at the screen, uses the mouse and keyboard, or runs a command. Then it checks the result. If the check fails, it keeps going. If every goal passes, it stops. Along the way it writes an event log so a run that gets killed can start again, and it writes down what did not work so it can avoid repeating the same mistake.

## Features

### Goal engine

The runtime keeps a task list until each goal's check has passed. A check is a command that must exit with status zero, or a screenshot compared with a description, a reference image, or both. Visual goals are first class, not an afterthought.

### Perception and control

On Windows: screen capture of monitors and windows that stays correct across monitors and display scaling, a pixel comparison with a reference image, a judge model that looks at a screenshot and says whether a visual goal is met, the UI Automation tree with each control's state, and mouse, keyboard, and scrolling through `SendInput`, all behind a guard that keeps actions inside the approved windows. The guard moves the pointer to a point and checks what is under it again before it presses, so a window that pops up in between takes no click, and it reads the pointer position back so a click never lands somewhere other than where it was aimed. After an action the runtime waits for the window to stop changing instead of for a fixed time, so a quick click is not padded out and a slow app still gets the time it needs. A whole sequence of actions can go out in one call with `desktop_batch`, which is the difference between a form filled in one step and one step per field. The agent runs as a normal user process, not as a Windows service, because a service cannot see or control the interactive desktop.

### Living memory

Memory corrects itself while it runs. When a command, test, check, or action fails or has no effect, the runtime writes it down right then, and when a later attempt works it links the fix to the failure. It also notices when the model says it was wrong, when an approach is reverted, when you correct it in a message, and when a fix or a passing check shows something worked. The model can add its own notes as it goes. Memory belongs to a project, found from the repository, and there is a global tier for what applies everywhere. A short project card with the commands, layout, conventions, and decisions of the project sits in the system message, and after that memory is shown only when something calls for it, within strict token budgets. A person can look after memory in the app or with `makingrest memory`: edit, pin, merge, move between scopes, retire, delete, export, and import.

Before a risky or repeated action the runtime looks up matching failures and lessons and shows them to the model, and afterwards it compares what happened with what memory said. Notes that keep being right gain confidence. Notes that reality contradicts lose it, get flagged, and are retired or replaced, with their history kept.

Three things keep a run from going round in circles. A ledger of everything the run has tried refuses an identical repeat once it has been tried twice without working, so the third attempt costs nothing instead of a step. When the run does get stuck, the runtime reads that ledger and names the shape of the loop, because each shape has a different way out: one action repeated, several differently worded attempts into the same failure, several actions that all changed nothing, or the same failure with nothing moving. And every record carries a second score next to confidence, measured from outcomes: whether showing it has actually helped, so advice with a track record outranks advice nobody has tried, which outranks advice that has misled.

At the end of a run the runtime writes down what it learned, so the next run starts higher up, and where it can see a change to the project that would help it writes a proposal for you to review. It never edits your files, changes a check, or lowers a threshold on its own. `makingrest debrief --run <id>` shows what it learned and what it suggests.

The store is a local SQLite file on the same machine. The design is in [docs/design/memory.md](docs/design/memory.md) and [docs/memory-v2.md](docs/memory-v2.md), and the measured results are in [docs/memory-v2-results.md](docs/memory-v2-results.md).

### Compaction

When the run context reaches 256k tokens, the runtime compacts it automatically so a long run can keep going without dropping the goal or the important history. Memory is saved before the reset, and a short carry block brings back the run's scratch notes and the records that helped, so lessons survive compaction, a crash, and a resume.

### Windows installer

A per user installer for Windows that does not need admin rights, with the desktop app and the CLI. It is unsigned. Keys can be saved from the app or with `makingrest keys set`, and live in Windows Credential Manager.

## The desktop app

MakingRest has a Windows app as well as the CLI. Start a run from a goal, watch its steps, checks, screenshots, and memory notes as they happen, stop it, resume it, and browse what the runtime remembers. It reads the same files the CLI writes, and it starts runs through the CLI, so the two always agree. The per user installer needs no admin rights and puts `makingrest` on your PATH. See [the desktop app in usage.md](docs/usage.md#the-desktop-app).

![A finished run in the app: steps on the left, the check that passed and the notes the run wrote on the right](docs/assets/app-run.png)

| New run | Runs | Memory |
| --- | --- | --- |
| ![New run: one goal box, a work folder, and Start](docs/assets/app-new-run.png) | ![Runs](docs/assets/app-runs.png) | ![Memory](docs/assets/app-memory.png) |

| Settings, Defaults | Settings, Keys |
| --- | --- |
| ![The defaults every run starts with, in plain words](docs/assets/app-settings.png) | ![Model keys saved in Windows Credential Manager](docs/assets/app-keys.png) |

## Building from source

You need a recent stable Rust toolchain. This repository pins `stable` in `rust-toolchain.toml`. On Windows you also need the Visual Studio 2022 C++ build tools. On Debian or Ubuntu, install a C toolchain with `sudo apt install build-essential`.

From the repository root:

```
cargo build --workspace
cargo test --workspace
cargo run -p makingrest-cli -- run --goal "Create a file named hello.txt containing the word hello" --model fake --workdir <folder>
```

These were run on Windows 11 with rustc 1.100.1, and CI runs the same build and tests on Windows and Linux. The last command uses the scripted fake model, so it needs no key. To use a real model, set its key and pass `--model <provider>:<model>`, for example `--model anthropic:claude-sonnet-4-5` or `--model ollama:llama3.2`. [docs/providers.md](docs/providers.md) covers every provider and the config file.

## Repository layout

The code is a Rust workspace under `crates`.

* `makingrest-core` holds the JSONL event log, the state folder and run ids, the agent loop, the supervisor, the desktop tools the model sees, and the model backed visual judge.
* `makingrest-goal` holds goals, checks (command or visual), and the test for when every goal has passed.
* `makingrest-memory` holds the record types, the confidence rule, the store and cross check traits, the local SQLite store, the per run attempt ledger that stops loops, the loop pattern reader, the feedback score, and the end of run debrief.
* `makingrest-perception` holds frames and PNG reading and writing, the screen hash, the pixel comparison, and visual checks with their judges, including one that replays recorded verdicts.
* `makingrest-control` holds the `Desktop` trait, the Windows backend (capture, UI Automation, `SendInput`), the guard that keeps actions in approved windows, the stop hotkey, and an in memory desktop for tests.
* `makingrest-app` is the desktop app: a Tauri 2 window with a small TypeScript front end in `ui`, the NSIS installer settings and hooks in `installer`, and `scripts/build-installer.ps1` to build it.
* `makingrest-helper` is the small window that the drive demo and the headed tests type into.
* `makingrest-models` holds the model provider trait, the message and tool call types, adapters for OpenAI compatible servers, Anthropic, and Gemini, the provider registry and config file, model capabilities, and the scripted fake model.
* `makingrest-tools` holds the shell, read_file, write_file, edit_file, finish, web_search, and web_fetch tools.
* `makingrest-cli` builds the `makingrest` program: `run`, `resume`, `log`, `runs`, `memory`, `debrief`, `providers`, `say`, `status`, and the desktop commands `windows`, `capture`, `drive`, `verify-visual`, and `stop`.

How to run it is in `docs/usage.md`, and how to pick a model provider is in `docs/providers.md`. The memory design is in `docs/design/memory.md` and `docs/memory-v2.md`, with the measured results in `docs/memory-v2-results.md`. Brand notes live in `docs/brand.md`. The README images are in `docs/assets`.

## License

Apache License 2.0. See LICENSE and NOTICE.

Made by [Rest](https://rest.ac)
