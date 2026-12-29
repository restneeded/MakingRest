# Configuration reference

Most people only need the app's Settings page. Use this to look something up: [config.toml](#configtoml), [providers](#providers), [models](#models), [which setting wins](#which-setting-wins), [environment variables](#environment-variables), [exit codes](#exit-codes).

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
# log_dirs = ["C:/Games/Demo/Logs"]   # searched for crashes
call_timeout_secs = 600                # one analysis-engine query
```

## Protected-process memory

Process access remains the default. To read a protected local process through the bundled, signed `xhunter2` driver, add this section with the absolute installed path to the bridge:

```toml
[workbench.bridge]
executable = 'C:\Program Files\MakingRest\payload\bin\makingrest-xhunter2-bridge.exe'
```

Run MakingRest elevated when the driver is first loaded. The bridge supports live reads, modules, and memory regions, but not writes. Select `configured_bridge` with the normal backend controls. MakingRest validates known bytes before using it and never falls back to process access if the driver fails. DMA remains a separate mode.

### Named bridges

`[workbench.bridge_catalog]` is an optional list of named bridges. It is only stored for now: runs still use `[workbench.bridge]`, which it does not change. Versions of MakingRest without this key refuse a file that has it.

```toml
[workbench.bridge_catalog]
version = 1                        # required

[[workbench.bridge_catalog.entries]]
id = "lab"                         # unique; lowercase letters, digits, - and _
name = "Lab bridge"

[workbench.bridge_catalog.entries.config]   # the same keys as [workbench.bridge]
executable = 'C:\Tools\lab-bridge.exe'
args = ["--device", "0"]
timeout_ms = 5000
max_message_bytes = 16777216
```

## Providers

Add a provider, or change a [built in one](providers.md#built-in-providers), under its name. This one runs with `--model lab` or `--model lab:<model>`.

```toml
[providers.lab]
base_url = "http://10.0.0.5:8000/v1"
api_key_env = "LAB_API_KEY"        # the variable's name, never the key
default_model = "qwen3-32b"
```

| Key | Use |
| --- | --- |
| `kind` | `openai_compat` (default for a new name), `azure_openai`, `anthropic`, or `gemini` |
| `api_version` | Azure only |
| `timeout_secs` | Longest a reply may go quiet. Default 300 |
| `stream` | `false` for a proxy that cannot stream |
| `headers`, `header_envs` | Extra headers: fixed values, or variable names for secrets |
| `extra_body` | Extra request fields, such as `{ temperature = 0.2 }` |
| `effort`, `thinking_budget` | As for a model, below |
| `reasoning_passback` | `details` (default), `content`, or `none`. Use `content` if the server wants `reasoning_content` back |
| `prompt_cache` | Anthropic only. `false` turns caching off |
| `capabilities` | `tools`, `images`, `reasoning`, `context_window`, `max_output_tokens`, and `guarded` for all its models |

### OpenAI, Anthropic, and Gemini

```toml
[providers.openai]
kind = "openai_compat"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"

[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
api_key_env = "ANTHROPIC_API_KEY"

[providers.gemini]
kind = "gemini"
base_url = "https://generativelanguage.googleapis.com/v1beta"
api_key_env = "GEMINI_API_KEY"
```

## Models

MakingRest guesses a model's limits from its name and prints them when a run starts. Correct a wrong guess, and add prices to see costs:

```toml
[models."silkcompute:deepseek-v4.1-flash-1214-uncensored"]
images = true
context_window = 1048576
input_price = 0.24                 # US dollars per million tokens
cached_price = 0.042
output_price = 0.90
```

| Key | Use | Guess for an unknown model |
| --- | --- | --- |
| `images` | Takes pictures | Yes if hosted, no if local |
| `context_window` | Tokens it can hold | 128,000 if hosted, 8,192 if local |
| `max_output_tokens` | Longest reply | 8,192 if hosted, 4,096 if local |
| `tools` | Takes tool calls, which a run needs | Yes |
| `guarded` | May decline a task. A planner gives such an executor smaller, more exact tasks | Yes, unless the name says refusals were removed, as `uncensored` or `abliterated` does |
| `effort` | `low`, `medium`, `high`, `xhigh`, or `max` | The model's own default |
| `thinking_budget` | Thinking tokens, for Gemini and Claude before 4.6 | None |

`guarded` changes only what the planner is told, never the executor's own prompt. Set it for a custom endpoint whose model name does not say:

```toml
[models."lab:house-tune"]
guarded = false
```

If a guarded executor declines a task, the planner rewrites or splits it once around the stated reason, without hiding what the work is for. After that it carries on with the rest and reports what was declined. To give the task to another model, change the executor with `makingrest set-executor`. One that is not guarded then takes the declined task as it was, without counting as a repeat.

## Which setting wins

The first one that is set wins.

| Setting | Order |
| --- | --- |
| Model | `--model`, `[roles] planner` when there is an executor, `default_model` |
| Executor | `--no-executor`, `--executor`, `[roles] executor` |
| Effort | `[roles] planner_effort` or `executor_effort`, the model, the provider |
| Base URL | `--base-url`, `<PROVIDER>_BASE_URL` (Azure: `AZURE_OPENAI_ENDPOINT`), `base_url`, built in |
| Key variable | `--api-key-env`, `api_key_env`, built in |
| Model limits | The model, the provider's `capabilities`, the guess |

## Environment variables

For model keys, see [providers.md](providers.md#built-in-providers).

| Variable | Use |
| --- | --- |
| `MAKINGREST_KEY_STORE=none` | Ignore saved keys and use only variables |
| `TAVILY_API_KEY`, `BRAVE_API_KEY` | Web search, Tavily first. Without either, DuckDuckGo is used, and when it gives no results, Parallel's free search, then Stack Overflow and Wikipedia |
| `GITHUB_TOKEN`, `GH_TOKEN` | GitHub. Without either, the `gh` login is used |
| `MAKINGREST_POWERSHELL` | PowerShell program to run. Default: PowerShell 7 if installed |
| `MAKINGREST_SHELL_HOST=0` | Start a new PowerShell for each command |
| `MAKINGREST_CLAUDE_CLI` | Claude Code program for [Claude Code (local)](providers.md#claude-code-local). Default: where its installer puts it, or on `PATH` |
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
