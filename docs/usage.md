# Using MakingRest

`makingrest <command> --help` lists every option. This page covers the ones you will need.

- [Running a goal](#running-a-goal), [goals and checks](#goals-and-checks), [following and resuming](#following-and-resuming)
- [Configuration](#configuration)
- [A planner and an executor](#a-planner-and-an-executor)
- [Tools](#tools), [desktop control](#seeing-and-driving-the-desktop), [binary analysis](#binary-analysis)
- [Memory](#memory)
- [The desktop app](#the-desktop-app), [workbench and menus](#game-cheat-workbench-and-overlay-menus)
- [Installing and building](#installing-and-building)

## Running a goal

```
makingrest run --goal "Make the tests pass" --verify "cargo test" --model <provider>:<model> --workdir <project>
```

| Option | Meaning |
| --- | --- |
| `--verify "<command>"` | A check that must exit 0. Repeatable |
| `--goal-file <file>` | Read the goal and checks from JSON |
| `--model` | `<provider>:<model>`, or `fake` to try the loop without a key. Default: `default_model` in the config |
| `--workdir` | Folder the agent works in. Default: the current folder |
| `--game-dir` | Game install folder the run may read but not write |
| `--max-steps`, `--max-time` | Budgets. Defaults: 50 steps and `30m` |
| `--image <file>` | Attach a picture, which also becomes a visual check. Repeatable |
| `--git-checkpoints` | Commit at the start and when a check first passes, so a stuck run can roll back. Runs `git init` if needed |

The model must support tool calls. [providers.md](providers.md) covers providers and keys.

| Exit code | Meaning |
| ---: | --- |
| 0 | Verified |
| 1 | Setup problem, such as a missing key |
| 3 | Stopped without finishing |
| 4 | Model error |
| 5 | Stuck |
| 6 | `verify-visual` or `drive` failed |
| 7 | Stopped by you |
| 8 | Needs review |

## Goals and checks

The model's claim that it is done is never enough. The runtime runs every check itself, then a finish audit looks for evidence of each requirement in the goal's text. A run ends as **verified** when both succeed. It ends as **needs review** when something is unproven, only you can judge it, or there are no checks.

```
makingrest status --run <run id>    # each requirement and what proved it
makingrest accept --run <run id>    # take the run as it is
```

A goal file can hold command checks, visual checks, and your own requirements:

```json
{
  "goal": "Fix the login page and keep clippy clean",
  "criteria": [
    {"description": "lint", "verify": {"kind": "command", "command": "cargo clippy -- -D warnings", "expect_exit": 0}},
    {"verify": {"kind": "visual", "description": "the dialog says Saved", "window": "Notes"}},
    {"verify": {"kind": "visual", "description": "the home page", "image": "shot.png", "reference_image": "expected.png", "threshold": 0.02}}
  ],
  "requirements": [
    {"text": "Survives a restart of the real server", "proof": "live_test"}
  ]
}
```

- `requirements` replaces the ones read from the goal. `proof` is `command`, `live_test`, `log`, `screenshot`, or `user_confirmation`.
- A visual check looks at `image`, or at the approved window. It is compared with `reference_image` when there is one, and otherwise judged by `--judge-model` or the run's own model. `--visual "<description>"` adds one from the command line.
- Checks run in PowerShell on Windows and `sh` elsewhere. If a check is itself wrong, the model can replace it with `update_check`. The change and its reason are logged and listed in the summary.

## Following and resuming

```
makingrest runs                                   # newest first
makingrest status --run <run id>                  # progress, tokens, cost
makingrest say <run id> "use tabs, not spaces"    # message a run; continues one that ended
makingrest stop --run <run id>                    # stop before the next step
makingrest resume --run <run id>                  # continue a killed or stopped run
makingrest log --run <run id>                     # the event log; --json for raw events
makingrest audit --run <run id>                   # where the tokens went
makingrest debrief --run <run id>                 # what it learned and suggests
```

Resuming runs every check again. A run that used up its budget needs a larger total: `--max-steps 120` gives 70 more to a run that used 50.

**Where data goes.** The state folder is `--state-dir`, then `MAKINGREST_HOME`, then `%LOCALAPPDATA%\MakingRest` on Windows or `~/.local/state/makingrest` elsewhere. It holds `config.toml`, `goals.db`, `memory.db`, `binary.db`, and `runs/<run id>/` with `events.jsonl` and screenshots.

**Long conversations** are compacted into a brief at 256,000 tokens, or 80 percent of a smaller context window. Change it with `--compact-at`.

## Configuration

`config.toml` in the state folder sets the defaults, and the app's Settings edit the same file. Command line flags win. [providers.md](providers.md#the-config-file) covers `[providers]`.

```toml
default_model = "openrouter:minimax/minimax-m4"

[run]
checks = ["cargo test"]
visual_checks = []
max_steps = 50
max_time = "30m"
allow_control = false     # mouse and keyboard, in approved windows only
apps = ["notepad.exe"]    # approved by program
windows = []              # approved by title
full_desktop = false
monitor = "primary"       # primary, all, an index, or a stable id
git_checkpoints = false
when_stuck = "normal"     # early, normal, or patient
research = true           # web_search and web_fetch
git = true                # git tools, and github when a token is found
github_writes = false     # allow pushes, comments, issues, and pull requests
disk_warn_gb = 5          # 0 is off
disk_stop_gb = 50         # pauses the run; 0 is off
keep_runs = 0             # keep only the newest run folders; 0 keeps all

[compaction]
compact_at = 256000

[roles]
planner = "venice:qwen-4-max"
executor = "venice:venice-uncensored-1-2"
executor_max_steps = 60   # at least 60
```

## A planner and an executor

A strong model can plan and review while a cheaper one does the work:

```
makingrest run --goal "Add a --json flag to export" --verify "cargo test" --model <planner> --executor <executor>
```

The planner only reads. It hands out pieces of work, each with its own files, steps, and checks, and up to ten executors can work at once. In a git repository each parallel executor gets its own worktree, and its changes are merged back when all are done. Changes outside its own files, or that no longer apply, are saved as patches and reported to the planner. An executor that gets stuck or uses up its steps asks the planner what to do.

```
makingrest stop --run <run id> --executor 2                          # stop one executor
makingrest set-executor --run <run id> --model <provider>:<model>    # from the next handoff
makingrest set-planner --run <run id> --model <provider>:<model>     # from the next step
```

`--no-executor` uses one model even when the config names an executor. Splitting is not always cheaper, since each model keeps its own prompt cache.

## Tools

A run can use a shell, background jobs, file reading and editing, search, web research, git, and memory.

**The shell is not sandboxed.** It runs as you, with your permissions. File tools stay inside the working folder, but a shell command can reach anything you can. Point runs at a folder you are happy for them to change.

**Game folder.** Commands that would visibly write to `--game-dir` are refused. A path hidden in a script, read from a file, or put together while the command runs is not caught.

**Web search** uses DuckDuckGo, or Tavily or Brave when `TAVILY_API_KEY` or `BRAVE_API_KEY` is set. `--no-research` turns it off.

**GitHub** needs `GITHUB_TOKEN`, `GH_TOKEN`, a token saved in the app, or a `gh auth login`. Runs can only read unless `github_writes` is on. Force pushes and pushes to the default branch are always refused.

**PowerShell.** `MAKINGREST_POWERSHELL` picks the program. `MAKINGREST_SHELL_HOST=0` starts a new one for each command.

## Seeing and driving the desktop

Windows only. A run sees only what you approve:

```
makingrest run --goal "Fill in the form and press Save" --window "Expense Form" --allow-control --model <provider>:<model>
```

- `--window <title>` approves windows whose title contains the text, `--process <exe>` approves an app, and `--full-screen` approves everything. The first two are repeatable.
- Without `--allow-control` the agent can look but not click or type.
- **Ctrl+Alt+Backspace** stops a run that has control.
- `--monitor` limits a run to one monitor: `primary`, `all`, an index, or an id from `makingrest monitors`.

Input is refused outside approved windows, when another window has focus, and while the screen is locked. So are system keys such as Alt+Tab, and shell commands that drive the mouse, keyboard, or screen. Programs the agent opens with `open_app` or `open_browser` are approved for that run.

```
makingrest windows                                          # open windows and monitors
makingrest monitors --identify                              # flash each monitor's number
makingrest capture --window "Calculator" --out frame.png
makingrest drive --demo                                     # control self test
makingrest verify-visual --image shot.png --goal "the heading reads MakingRest" --model <provider>:<model>
```

## Binary analysis

Every run has these tools, backed by the bundled Ghidra, dnSpyEx, and Detect It Easy:

| Tool | Use |
| --- | --- |
| `re_probe` | Identify a file and show what earlier runs saved about it |
| `re_inspect` | Sections, imports, exports, strings, resources, .NET types |
| `re_search` | Strings, symbols, procedures, instructions, byte patterns |
| `re_decompile` | Pseudocode, assembly, callers, and callees |
| `re_trace` | Call graphs and paths in native code |
| `re_evidence` | Save and list offsets, structs, and findings |
| `re_crash_logs`, `re_crash_analyze`, `re_crash_correlate` | Find crashes, read a minidump, and map it to code |

The first decompile of a large binary can take many minutes; later ones reuse the cache. Optional settings:

```toml
[re]
ghidra = "C:/Tools/ghidra_12.2"         # instead of the bundled one
log_dirs = ["C:/Games/Demo/Logs"]       # searched for crashes
decompile_timeout_secs = 1800
```

## Memory

Memory records what failed, what fixed it, and what you correct, and shows the relevant parts to later runs. Each project has its own; records can also be global or belong to a [game](cheat-memory.md). Secrets are masked before anything is saved.

```
makingrest memory list                          # active and flagged records
makingrest memory search "linker error"
makingrest memory show 12                       # one record with its history
makingrest memory --add "The build needs Node 20" --project myapp
makingrest memory edit 12 --action "new text"
makingrest memory pin 12                        # always shown
makingrest memory scope 12 global               # or a project name, or game:<id>
makingrest memory retire 12                     # undo with restore
makingrest memory delete 12                     # retire and never capture again
makingrest memory purge 12 --yes                # erase for good
makingrest memory why <run id>                  # what a run was shown
makingrest memory export --out memory.md        # and import memory.md
```

```toml
[memory]
enabled = true            # false gives each run an empty memory
curate = "balanced"       # off, rules, balanced, or model
scan_project = true       # read build files for commands and layout
```

**Clean** on the app's Memory page deletes all of `memory.db`. [memory-v2.md](memory-v2.md) explains the design.

### When a run is stuck

The runtime watches for repeated failures and lack of progress. It consults memory, blocks approaches known to fail, asks for a different one, starts a fresh context, rolls back to a git checkpoint, and finally stops with a report. An exact action that has failed twice and never worked is refused the third time.

## The desktop app

The app and the CLI share the same files, so a run started in one shows in the other. Runs keep going when the window is closed.

- **New run:** the goal, folder, and images, with cheat setup and options folded below.
- **Run view:** live steps, checks, screenshots, usage, and a message box. A planner and its executors each have their own.
- **Runs, Memory, Menus:** past runs, what memory holds, and the overlay menu builder.
- **Settings:** models, run defaults, keys, tool readiness, DMA pairing, and the config file.

## Game-cheat workbench and overlay menus

```
makingrest run --goal "..." --mode external --game demo --menu-template default --game-dir "C:\Games\Demo"
```

- `--mode` is `external`, `internal`, or `dma`. DMA needs the helper installed on the game PC and paired under Settings, System.
- `--game` loads a saved [game profile](cheat-memory.md). Without it, the game is detected from the first binary probed.
- `--menu-template` takes a saved id or a file. The run keeps its own copy.

Design menus on the app's **Menus** page. Templates are JSON in `<state folder>\menu-templates`. Check or build one without a game:

```
makingrest-wb menu check --template <id|file>
makingrest-wb menu generate --template <id|file> --out <folder>
```

### Menu templates

```json
{
  "schema": 2,
  "id": "demo",
  "name": "Demo",
  "widgets": [
    {"id": "pages", "kind": "tabs", "label": "", "x": 20, "y": 20, "w": 420, "h": 30, "options": ["Aim", "Visuals"]},
    {"id": "aim-key", "kind": "keybind", "label": "Aim key", "x": 32, "y": 70, "w": 220, "h": 32, "key": "MOUSE4", "mode": "hold", "bind": "aim_key", "page": {"tabs": "pages", "name": "Aim"}},
    {"id": "loot", "kind": "multi_select", "label": "Loot", "x": 32, "y": 70, "w": 200, "h": 30, "options": ["Weapons", "Ammo"], "default": ["Ammo"], "bind": "loot", "page": {"tabs": "pages", "name": "Visuals"}},
    {"id": "ammo-color", "kind": "color_picker", "label": "Ammo", "x": 32, "y": 110, "w": 200, "h": 30, "default": "#FF404080", "bind": "ammo_color", "page": {"tabs": "pages", "name": "Visuals"}, "visible_when": {"control": "loot", "is": "Ammo"}},
    {"id": "save", "kind": "button", "label": "Save", "x": 20, "y": 460, "w": 120, "h": 32, "action": "save"}
  ]
}
```

| Field | Meaning |
| --- | --- |
| `bind` | The widget's name in the generated C++ `State`: unique, lowercase letters, digits, and single `_` |
| `mode` | For a keybind: `hold`, `toggle`, or `always` |
| `action` | For a button: `close`, `reset`, `save`, or `load` |
| `page` | The tab a widget belongs to. Without one it is on every page |
| `visible_when`, `enabled_when` | `{"control": "<id>", "is": <value>}` or `{"attached": true}` |

The [overlay README](../payload/templates/overlay-d3d11/README.md) shows how a cheat reads these values.

## Installing and building

The installer needs no admin rights. It installs to `%LOCALAPPDATA%\MakingRest`, adds `makingrest` to your PATH, and keeps your runs, memory, and config when uninstalled. The exe is unsigned, so SmartScreen may ask first: choose More info, then Run anyway. After setting a key in an environment variable, restart the app.

The [README](../README.md#build-from-source) has the build steps and [bundle.md](bundle.md) covers the installer. To work on the app with hot reload:

```powershell
cargo build -p makingrest-cli
cd crates/makingrest-app/ui
npm ci
npx tauri dev
```

The tests that drive the real desktop are off by default. With the screen unlocked:

```powershell
$env:MAKINGREST_HEADED = "1"
cargo test -p makingrest-cli --test phase3_exit_test -- --ignored
```

`makingrest bench` times the harness itself, without a model.
