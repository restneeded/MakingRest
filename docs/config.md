# Configuration reference

## config.toml

The file is `%LOCALAPPDATA%\MakingRest\config.toml`, or `~/.local/state/makingrest/config.toml` on Linux. The app's Settings edit the same file, and command line options win over it.

Every key is optional. Active lines show the defaults; lines starting with `#` are examples. A misspelled key is an error.

```toml
# default_model = "openrouter:minimax/minimax-m4"

[run]
max_steps = 50
max_time = "30m"
# checks = ["cargo test"]          # used when a run names no checks
# visual_checks = ["the page has a Buy button"]
# apps = ["notepad.exe"]           # programs a run may see
# windows = ["Expense Form"]       # window titles a run may see
full_desktop = false               # see everything
allow_control = false              # use the mouse and keyboard
monitor = "primary"                # primary, all, or an id from `makingrest monitors`
when_stuck = "normal"              # early, normal, or patient
research = true                    # web search and fetch
git = true                         # git and GitHub tools
github_writes = false              # push, comment, open issues and PRs
git_checkpoints = false            # commit at the start and after passing checks
disk_warn_gb = 5                   # 0 turns it off
disk_stop_gb = 50                  # pauses the run; 0 turns it off
keep_runs = 0                      # newest run folders to keep; 0 keeps all

[roles]
# planner = "venice:qwen-4-max"
# executor = "venice:venice-uncensored-1-2"   # turns on planning for every run
executor_max_steps = 60            # 60 is also the least

[compaction]
compact_at = 256000                # tokens

[memory]
enabled = true
curate = "balanced"                # off, rules, balanced, or model
scan_project = true                # read build files for commands and layout

[re]
# ghidra = "C:/Tools/ghidra_12.2"  # instead of the bundled one
# log_dirs = ["C:/Games/Demo/Logs"]   # searched for crashes
decompile_timeout_secs = 1800
```

For `[providers]` and `[models]`, see [providers.md](providers.md#the-config-file).

## Environment variables

| Variable | Use |
| --- | --- |
| `TAVILY_API_KEY`, `BRAVE_API_KEY` | Web search, Tavily first. Without either, DuckDuckGo is used |
| `GITHUB_TOKEN`, `GH_TOKEN` | GitHub. Without either, the `gh` login is used |
| `MAKINGREST_POWERSHELL` | PowerShell program to run. Default: PowerShell 7 if installed |
| `MAKINGREST_SHELL_HOST=0` | Start a new PowerShell for each command |
| `MAKINGREST_CONFIG` | Another config file |
| `MAKINGREST_HOME` | Another state folder |

Search and GitHub keys can also be saved in the app under Settings, Keys.

## Exit codes

| Code | Meaning |
| ---: | --- |
| 0 | Verified or finished |
| 1 | Setup problem, such as a missing key |
| 2 | Wrong command or option |
| 3 | Stopped without finishing, such as out of steps or time |
| 4 | Model error |
| 5 | Stuck |
| 6 | `verify-visual` or `drive` failed |
| 7 | Stopped by you |
| 8 | Needs review |
