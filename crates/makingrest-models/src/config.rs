//! The optional config file, `config.toml` in the state folder.
//!
//! It names providers beyond the built in ones, changes settings for built in ones, and
//! corrects capability guesses. It never holds API keys. A provider names the environment
//! variable its key lives in with `api_key_env`.

use crate::capabilities::{CapabilityOverrides, Price};
use crate::registry::{ProviderKind, ReasoningPassback};
use crate::{Effort, ModelError};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// Environment variable that points at a config file somewhere else.
pub const CONFIG_ENV: &str = "MAKINGREST_CONFIG";
pub const CONFIG_FILE_NAME: &str = "config.toml";

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Model spec used when `--model` is not given, such as `openrouter:minimax/minimax-m4`.
    pub default_model: Option<String>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderEntry>,
    /// Keyed by the full spec, such as `"ollama:qwen2.5-coder:14b"`.
    #[serde(default)]
    pub models: BTreeMap<String, ModelEntry>,
    /// When runs compact their context. The providers ignore this section. The supervisor
    /// in `makingrest-core` reads it.
    #[serde(default)]
    pub compaction: CompactionSection,
    /// Where the living memory is kept.
    #[serde(default)]
    pub memory: MemorySection,
    /// Defaults for `makingrest run`. A flag on the command line always wins.
    #[serde(default)]
    pub run: RunSection,
    /// A planner model that hands the work to a cheaper executor model.
    #[serde(default)]
    pub roles: RolesSection,
    /// Reverse engineering mode and where its tools live.
    #[serde(default)]
    pub re: ReSection,
    /// Game-cheat workbench: mode, guidance, and overlay scope. Additive only.
    #[serde(default)]
    pub workbench: WorkbenchSection,
    /// Legacy: Cheat Engine settings. Accepted and ignored.
    #[serde(default)]
    pub cheat_engine: CheatEngineSection,
    /// Paired LAN agent endpoint and device settings.
    #[serde(default)]
    pub remote: RemoteSection,
    /// DMA card, MemProcFS mount, and capture-card/HID fallback settings.
    #[serde(default)]
    pub dma: DmaSection,
}

/// Game-cheat workbench settings. Every key is optional and additive.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkbenchSection {
    /// Give runs the workbench guidance and helper env. Default on.
    pub enabled: Option<bool>,
    /// `external` (default), `internal`, or `dma`.
    pub mode: Option<String>,
    /// Timeout for `verify number`, in milliseconds. Default 5000.
    pub verify_timeout_ms: Option<u64>,
    /// An overlay process approved for screenshots and OCR.
    pub overlay_process: Option<String>,
    /// The memory bridge program to run, with its arguments and limits.
    pub bridge: Option<makingrest_wbcore::BridgeConfig>,
    /// Named bridge programs, kept apart from `bridge`. Runs do not use them yet.
    pub bridge_catalog: Option<makingrest_wbcore::BridgeCatalog>,
}

/// Legacy: the retired Cheat Engine backend. Every key is accepted and ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheatEngineSection {
    pub lifecycle: Option<String>,
    pub driver: Option<String>,
    pub driver_service: Option<String>,
    pub visible: Option<bool>,
}

/// Paired LAN agent settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteSection {
    /// `host:port` of the paired agent.
    pub endpoint: Option<String>,
    /// TCP port for the agent listener. Default 43655.
    pub port: Option<u16>,
    /// The paired device id, when selecting a stored pairing explicitly.
    pub device_id: Option<String>,
}

/// DMA and capture-card settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DmaSection {
    /// The MemProcFS mount the harness helper reads (for example `M:\`).
    pub memprocfs_root: Option<std::path::PathBuf>,
    /// The MemProcFS mount visible on a paired machine where the cheat is launched.
    pub target_memprocfs_root: Option<std::path::PathBuf>,
    /// The DMA device string for MemProcFS (`fpga`, `pcileech`, ...).
    pub device: Option<String>,
    /// `agent` (default) or `card_hid` for screen/input.
    pub transport: Option<String>,
    /// `paired` (default) launches the cheat on the paired machine; `host` launches locally.
    pub launch: Option<String>,
    /// Capture device name for the capture-card fallback.
    pub capture_device: Option<String>,
    /// Serial port for the Arduino HID fallback, e.g. `COM4`.
    pub hid_port: Option<String>,
}

/// Binary analysis settings. Analysis is always on; caps, timeouts, and `log_dirs` stay
/// active. `enabled`, `install_dir`, `node`, `ghidra`, `ida`, `hopper`, `kuna`,
/// `decompile_timeout_secs`, and `server_side_families` are legacy keys kept parseable and ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReSection {
    /// Legacy: runs always get the analysis tools. Accepted and ignored.
    pub enabled: Option<bool>,
    /// Legacy: the old managed REA install folder. Accepted and ignored.
    pub install_dir: Option<std::path::PathBuf>,
    /// Legacy: Node.js was only needed for REA. Accepted and ignored.
    pub node: Option<std::path::PathBuf>,
    /// Legacy: Ghidra override. Accepted and ignored.
    pub ghidra: Option<std::path::PathBuf>,
    /// Legacy: IDA override. Accepted and ignored.
    pub ida: Option<std::path::PathBuf>,
    /// Legacy: Hopper override. Accepted and ignored.
    pub hopper: Option<std::path::PathBuf>,
    /// Legacy: Kuna override. Accepted and ignored.
    pub kuna: Option<std::path::PathBuf>,
    /// Most bytes of one tool result sent to the model; larger ones are spilled to a file.
    /// Default 6144.
    pub max_output_bytes: Option<usize>,
    /// Longest one xref, index, or IL call may take, in seconds. Default 600.
    pub call_timeout_secs: Option<u64>,
    /// Legacy: Ghidra decompile limit. Accepted and ignored.
    pub decompile_timeout_secs: Option<u64>,
    /// Longest importing/analyzing a binary or building a dnSpy project may take, in
    /// seconds. Default 1200.
    pub open_timeout_secs: Option<u64>,
    /// Legacy: old REA family filter. Accepted and ignored.
    pub server_side_families: Option<bool>,
    /// Folders where an app or game writes its own logs, read by `re_crash_logs`.
    #[serde(default)]
    pub log_dirs: Vec<std::path::PathBuf>,
}

/// Models for a run split between a planner and an executor. With an executor set, the
/// run's model plans: it looks around, writes a plan, and hands each piece of work to the
/// executor, which runs it as a run of its own and reports back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RolesSection {
    /// The planner, as a spec. Used when `--model` is not given, before `default_model`.
    pub planner: Option<String>,
    /// The executor, as a spec. Setting it turns planning on for every run, unless the
    /// run is started with `--no-executor`.
    pub executor: Option<String>,
    /// Effort for the run's model, the planner when the run hands work off. It wins over
    /// the effort in the provider and model entries.
    pub planner_effort: Option<Effort>,
    /// Effort for the executor.
    pub executor_effort: Option<Effort>,
    /// The steps one piece of handed off work gets before its planner checks in. The
    /// planner may give a piece more, never fewer. Default 60, which is also the least: a
    /// smaller number is corrected in the file when the CLI reads it.
    pub executor_max_steps: Option<u32>,
}

/// Defaults for new runs, so the CLI and the desktop app start runs the same way.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSection {
    /// Let the agent use the mouse and keyboard in the approved windows.
    pub allow_control: Option<bool>,
    /// Window titles the agent may see when a run names none, as `--window` does.
    #[serde(default)]
    pub windows: Vec<String>,
    /// Apps the agent may see when a run names none, by executable name, as `--process`.
    #[serde(default)]
    pub apps: Vec<String>,
    /// Approve the whole desktop when a run names no windows, as `--full-screen`.
    pub full_desktop: Option<bool>,
    /// Commands that must exit 0, used when a run gives no checks of its own.
    #[serde(default)]
    pub checks: Vec<String>,
    /// Visual checks, used when a run gives no checks of its own.
    #[serde(default)]
    pub visual_checks: Vec<String>,
    pub max_steps: Option<u32>,
    /// Such as `30m` or `2h`.
    pub max_time: Option<String>,
    /// Commit to git at the start and after each passing check, in folders that are git
    /// repositories.
    pub git_checkpoints: Option<bool>,
    /// Judge for visual checks, as `<provider>:<model>`.
    pub judge_model: Option<String>,
    /// How soon a run counts as stuck: `early`, `normal`, or `patient`.
    pub when_stuck: Option<String>,
    /// Which monitor computer control uses: `primary` (the default), `all`, or a stable
    /// monitor id from `makingrest windows`. A monitor that is not connected any more
    /// falls back to the primary one.
    pub monitor: Option<String>,
    /// Give the model `web_search` and `web_fetch`. On unless this is `false`.
    pub research: Option<bool>,
    /// Give the model the git tools and `github`. On unless this is `false`.
    pub git: Option<bool>,
    /// Let the model push branches and comment, open issues, and open pull requests on
    /// GitHub, which act in public under the person's account. Off unless `true`.
    pub github_writes: Option<bool>,
    /// Tell the model once the run has added this many gigabytes to the working folder.
    /// Default 5. 0 turns the warning off.
    pub disk_warn_gb: Option<u64>,
    /// Pause the run once it has added this many gigabytes to the working folder, so it
    /// can be resumed after making room. Default 50. 0 turns the limit off.
    pub disk_stop_gb: Option<u64>,
    /// Keep only this many of the newest run folders, removing older finished ones when a
    /// run starts. Default 0, which keeps every run.
    pub keep_runs: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactionSection {
    /// Compact once the conversation reaches this many tokens. The default is 256,000.
    /// A model with a smaller context window compacts at 80 percent of that window.
    pub compact_at: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemorySection {
    /// The memory database. A relative path is taken from the state folder. The default
    /// is `memory.db` in the state folder.
    pub path: Option<std::path::PathBuf>,
    /// Use memory at all. Default on. Off, runs neither read nor write the store.
    pub enabled: Option<bool>,
    /// Capture the model's own admissions of a mistake. Default on.
    pub capture_self_admissions: Option<bool>,
    /// Capture corrections and approval from the person's messages. Default on.
    pub capture_corrections: Option<bool>,
    /// Capture fixes and approaches that worked and still held at run end. Default on.
    pub capture_wins: Option<bool>,
    /// Scan the project's manifests on its first run and when they change. Default on.
    pub scan_project: Option<bool>,
    /// Also read the model's reasoning for admissions. Default off, because it is long
    /// and noisy.
    pub scan_reasoning: Option<bool>,
    /// How much curation runs: off, rules, balanced, or model. Default balanced.
    pub curate: Option<String>,
    /// The model for the run end reflection, as a spec. Empty means the run's model.
    pub reflect_model: Option<String>,
    /// Most tokens of memory at run start: the project card plus goal records. Default 1200.
    pub start_budget: Option<usize>,
    /// Most tokens of memory in one step briefing. Default 300.
    pub step_budget: Option<usize>,
    /// Most tokens of memory when the run looks stuck. Default 600.
    pub stuck_budget: Option<usize>,
    /// Most tokens of memory after a compaction. Default 1500.
    pub compaction_budget: Option<usize>,
    /// Most tokens of memory over a whole run, also kept under 5 percent of the context
    /// window. Default 12000.
    pub run_budget: Option<usize>,
    /// Embeddings for retrieval. Only `off` exists for now.
    pub embeddings: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderEntry {
    /// Wire format. Defaults to the built in provider's, or `openai_compat` for a new name.
    pub kind: Option<ProviderKind>,
    pub base_url: Option<String>,
    /// Name of the environment variable holding the API key.
    pub api_key_env: Option<String>,
    /// Only here so a key pasted into the file is refused with a clear message.
    pub api_key: Option<toml::Value>,
    /// Extra request headers with fixed values.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Extra request headers whose values come from environment variables. The map goes
    /// from header name to variable name. Use this for anything secret.
    #[serde(default)]
    pub header_envs: BTreeMap<String, String>,
    /// Model used when the spec is only the provider name.
    pub default_model: Option<String>,
    /// Azure OpenAI `api-version`. When set, requests use the deployment style URL.
    pub api_version: Option<String>,
    /// Fields added to the top level of every request body, such as `temperature`.
    #[serde(default)]
    pub extra_body: Map<String, Value>,
    pub reasoning_passback: Option<ReasoningPassback>,
    /// Token budget for extended thinking on Gemini and on Claude models before 4.6.
    /// Later Claude models refuse a budget; set `effort` for them instead.
    pub thinking_budget: Option<u32>,
    /// How hard the model thinks: low, medium, high, xhigh, or max. Sent to Anthropic as
    /// `output_config.effort` and to OpenAI style reasoning models as `reasoning_effort`.
    pub effort: Option<Effort>,
    /// Stream replies. On by default for every provider, so a reply that takes minutes is
    /// not cut off. Turn it off for a proxy that cannot.
    pub stream: Option<bool>,
    /// Ask Anthropic to cache the repeated start of each request. On by default.
    pub prompt_cache: Option<bool>,
    /// Longest a request may take, in seconds. A streamed reply may run longer: this is
    /// then the longest it may go quiet. Default 300.
    pub timeout_secs: Option<u64>,
    /// Capability overrides for every model of this provider.
    #[serde(default)]
    pub capabilities: CapabilityOverrides,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelEntry {
    pub tools: Option<bool>,
    pub images: Option<bool>,
    pub reasoning: Option<bool>,
    pub context_window: Option<u32>,
    pub max_output_tokens: Option<u32>,
    /// Whether the model keeps its refusals, which changes how a planner briefs it.
    pub guarded: Option<bool>,
    pub thinking_budget: Option<u32>,
    pub effort: Option<Effort>,
    /// US dollars per million input tokens. With `output_price`, sets the price the
    /// run shows costs with, for a provider that does not report them.
    pub input_price: Option<f64>,
    /// US dollars per million output tokens.
    pub output_price: Option<f64>,
    /// US dollars per million input tokens read from the cache. Defaults to the input
    /// price.
    pub cached_price: Option<f64>,
}

impl ModelEntry {
    pub fn overrides(&self) -> CapabilityOverrides {
        CapabilityOverrides {
            tools: self.tools,
            images: self.images,
            reasoning: self.reasoning,
            context_window: self.context_window,
            max_output_tokens: self.max_output_tokens,
            guarded: self.guarded,
            price: match (self.input_price, self.output_price) {
                (Some(input), Some(output)) => {
                    Some(Price::from_dollars(input, output, self.cached_price))
                }
                _ => None,
            },
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, ModelError> {
        let config: Config = toml::from_str(text)
            .map_err(|e| ModelError::Config(format!("config file is not valid: {e}")))?;
        for (name, entry) in &config.providers {
            if entry.api_key.is_some() {
                return Err(ModelError::Config(format!(
                    "[providers.{name}] has api_key. Keys are not read from the config file. Put the key in an environment variable and name it with api_key_env"
                )));
            }
        }
        Ok(config)
    }

    /// Reads `path`. A missing file is an empty config unless `required` is set.
    pub fn load(path: &Path, required: bool) -> Result<Self, ModelError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text)
                .map_err(|e| ModelError::Config(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => Ok(Self::default()),
            Err(e) => Err(ModelError::Config(format!(
                "could not read config file {}: {e}",
                path.display()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn run_defaults_parse() {
        let config = super::Config::parse(
            "[run]\nallow_control = true\napps = [\"notepad.exe\"]\nchecks = [\"cargo test\"]\nmax_time = \"15m\"\nwhen_stuck = \"patient\"\n",
        )
        .unwrap();
        assert_eq!(config.run.allow_control, Some(true));
        assert_eq!(config.run.apps, ["notepad.exe"]);
        assert_eq!(config.run.checks, ["cargo test"]);
        assert_eq!(config.run.max_time.as_deref(), Some("15m"));
        assert_eq!(config.run.when_stuck.as_deref(), Some("patient"));
        assert!(super::Config::parse("[run]\nunknown = 1\n").is_err());
    }

    #[test]
    fn re_section_parses() {
        let config = super::Config::parse(
            "[re]\nenabled = true\nmax_output_bytes = 8192\nlog_dirs = ['C:/Games/Foo/Logs']\n",
        )
        .unwrap();
        assert_eq!(config.re.enabled, Some(true));
        assert_eq!(config.re.max_output_bytes, Some(8192));
        assert_eq!(config.re.log_dirs.len(), 1);
        assert!(super::Config::parse("[re]\nunknown = 1\n").is_err());
        assert_eq!(super::Config::parse("").unwrap().re.enabled, None);
    }

    use super::*;

    #[test]
    fn full_example_parses() {
        let config = Config::parse(
            r#"
default_model = "work:qwen3-32b"

[providers.work]
kind = "openai_compat"
base_url = "http://10.0.0.5:8000/v1"
api_key_env = "WORK_KEY"
headers = { "X-Team" = "infra" }
header_envs = { "X-Gateway-Token" = "WORK_GATEWAY_TOKEN" }
extra_body = { temperature = 0.2, reasoning = { effort = "low" } }
reasoning_passback = "content"
timeout_secs = 120

[providers.work.capabilities]
context_window = 65536

[models."anthropic:claude-opus-4-1"]
thinking_budget = 8000
images = true

[models."anthropic:claude-opus-5-5"]
effort = "xhigh"
"#,
        )
        .unwrap();
        assert_eq!(config.default_model.as_deref(), Some("work:qwen3-32b"));
        let work = &config.providers["work"];
        assert_eq!(work.kind, Some(ProviderKind::OpenAiCompat));
        assert_eq!(work.headers["X-Team"], "infra");
        assert_eq!(work.extra_body["reasoning"]["effort"], "low");
        assert_eq!(work.reasoning_passback, Some(ReasoningPassback::Content));
        assert_eq!(work.capabilities.context_window, Some(65536));
        assert_eq!(
            config.models["anthropic:claude-opus-4-1"].thinking_budget,
            Some(8000)
        );
        assert_eq!(
            config.models["anthropic:claude-opus-5-5"].effort,
            Some(Effort::Xhigh)
        );
    }

    #[test]
    fn a_model_entry_sets_a_price_only_with_both_input_and_output() {
        let config = Config::parse(
            "[models.\"work:big\"]\ninput_price = 3.0\noutput_price = 15.0\ncached_price = 0.3\n\n[models.\"work:half\"]\ninput_price = 1.0\n",
        )
        .unwrap();
        let price = config.models["work:big"].overrides().price.unwrap();
        assert_eq!(
            (price.input, price.output, price.cached),
            (3_000_000, 15_000_000, Some(300_000))
        );
        assert!(config.models["work:half"].overrides().price.is_none());
    }

    #[test]
    fn run_sections_parse() {
        let config =
            Config::parse("[compaction]\ncompact_at = 64000\n\n[memory]\npath = \"mem/a.db\"\n")
                .unwrap();
        assert_eq!(config.compaction.compact_at, Some(64000));
        assert_eq!(config.memory.path.as_deref(), Some(Path::new("mem/a.db")));
        assert!(Config::parse("[compaction]\nlimit = 5\n").is_err());
    }

    #[test]
    fn roles_name_a_planner_and_an_executor_with_their_own_effort() {
        let config = Config::parse(
            "[roles]\nplanner = \"anthropic:claude-opus-5-5\"\nexecutor = \"anthropic:claude-haiku-5-5\"\nplanner_effort = \"high\"\nexecutor_effort = \"low\"\nexecutor_max_steps = 25\n",
        )
        .unwrap();
        assert_eq!(
            config.roles.planner.as_deref(),
            Some("anthropic:claude-opus-5-5")
        );
        assert_eq!(
            config.roles.executor.as_deref(),
            Some("anthropic:claude-haiku-5-5")
        );
        assert_eq!(config.roles.planner_effort, Some(Effort::High));
        assert_eq!(config.roles.executor_effort, Some(Effort::Low));
        assert_eq!(config.roles.executor_max_steps, Some(25));
        assert!(Config::parse("[roles]\nworker = \"x:y\"\n").is_err());
    }

    #[test]
    fn memory_capture_switches_parse_and_default_to_unset() {
        let config = Config::parse(
            "[memory]\ncapture_self_admissions = false\ncapture_corrections = true\ncapture_wins = false\nscan_project = false\nscan_reasoning = true\n",
        )
        .unwrap();
        assert_eq!(config.memory.capture_self_admissions, Some(false));
        assert_eq!(config.memory.capture_corrections, Some(true));
        assert_eq!(config.memory.capture_wins, Some(false));
        assert_eq!(config.memory.scan_project, Some(false));
        assert_eq!(config.memory.scan_reasoning, Some(true));
        let empty = Config::parse("").unwrap();
        assert_eq!(empty.memory.capture_wins, None);
        assert_eq!(empty.memory.curate, None);
        let curate =
            Config::parse("[memory]\ncurate = \"rules\"\nreflect_model = \"openrouter:x\"\n")
                .unwrap();
        assert_eq!(curate.memory.curate.as_deref(), Some("rules"));
        assert_eq!(curate.memory.reflect_model.as_deref(), Some("openrouter:x"));
        assert!(Config::parse("[memory]\ncapture_everything = true\n").is_err());
    }

    #[test]
    fn keys_in_the_file_are_refused() {
        let error = Config::parse("[providers.openai]\napi_key = \"sk-123\"\n").unwrap_err();
        let shown = error.to_string();
        assert!(shown.contains("api_key_env"), "{shown}");
        assert!(!shown.contains("sk-123"), "{shown}");
    }

    #[test]
    fn unknown_fields_and_bad_toml_are_errors() {
        assert!(Config::parse("[providers.x]\nbase_ur = \"http://a\"\n").is_err());
        assert!(Config::parse("not = [toml").is_err());
    }

    #[test]
    fn missing_file_is_empty_unless_required() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(Config::load(&path, false).unwrap(), Config::default());
        assert!(Config::load(&path, true).is_err());
    }

    #[test]
    fn workbench_sections_parse_and_unknown_keys_are_refused() {
        let config = Config::parse(
            "[workbench]\nenabled = true\nmode = \"internal\"\nverify_timeout_ms = 7000\noverlay_process = \"overlay.exe\"\n\
             [remote]\nendpoint = \"192.168.1.20:43655\"\nport = 43655\ndevice_id = \"abc\"\n\
             [dma]\nmemprocfs_root = 'M:\\\\'\ntarget_memprocfs_root = 'N:\\\\'\ndevice = \"fpga\"\ntransport = \"card_hid\"\nlaunch = \"host\"\ncapture_device = \"HDMI\"\nhid_port = \"COM4\"\n",
        )
        .unwrap();
        assert_eq!(config.workbench.mode.as_deref(), Some("internal"));
        assert_eq!(config.workbench.verify_timeout_ms, Some(7000));
        assert_eq!(config.remote.port, Some(43655));
        assert_eq!(config.dma.transport.as_deref(), Some("card_hid"));
        assert_eq!(config.dma.launch.as_deref(), Some("host"));
        assert!(Config::parse("[workbench]\nunknown = 1\n").is_err());
        assert!(Config::parse("[dma]\nunknown = 1\n").is_err());
        let empty = Config::parse("").unwrap();
        assert_eq!(empty.workbench, super::WorkbenchSection::default());
        assert!(empty.workbench.bridge.is_none());
    }

    #[test]
    fn retired_backend_keys_still_parse_and_other_unknown_keys_do_not() {
        const OLD: &str = include_str!("../../../fixtures/config/retired-backends.toml");
        let all = Config::parse(OLD).unwrap();
        assert_eq!(all.default_model.as_deref(), Some("ollama:llama3.2"));
        assert_eq!(all.run.max_steps, Some(40));
        assert_eq!(all.workbench.mode.as_deref(), Some("internal"));
        assert_eq!(all.re.call_timeout_secs, Some(300));

        // The same file with none of the retired keys, then with each one alone.
        const CHEAT_ENGINE: [&str; 4] = [
            "lifecycle = \"short-lived\"\n",
            "driver = \"driver\"\n",
            "driver_service = \"MakingRestDbk\"\n",
            "visible = false\n",
        ];
        const RE: [&str; 2] = [
            "ghidra = \"C:/Tools/ghidra_12.2\"\n",
            "decompile_timeout_secs = 1800\n",
        ];
        let mut current = OLD.replace("[cheat_engine]\n", "");
        for key in CHEAT_ENGINE.iter().chain(&RE) {
            assert!(current.contains(key), "{key}");
            current = current.replace(key, "");
        }
        let kept = Config::parse(&current).unwrap();
        let alone = CHEAT_ENGINE
            .iter()
            .map(|key| format!("{current}\n[cheat_engine]\n{key}"))
            .chain([format!("{current}\n[cheat_engine]\n")])
            .chain(
                RE.iter()
                    .map(|key| current.replace("[re]\n", &format!("[re]\n{key}"))),
            );
        for text in alone.chain([OLD.to_string()]) {
            let mut config = Config::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
            // Apart from the ignored keys, it reads as the current file does.
            config.cheat_engine = CheatEngineSection::default();
            config.re.ghidra = None;
            config.re.decompile_timeout_secs = None;
            assert_eq!(config, kept, "{text}");
        }

        for text in [
            format!("unknown = 1\n{OLD}"),
            format!("{OLD}\n[ghidra]\n"),
            OLD.replace("[re]\n", "[re]\nunknown = 1\n"),
            OLD.replace("[cheat_engine]\n", "[cheat_engine]\nunknown = 1\n"),
        ] {
            let error = Config::parse(&text).unwrap_err().to_string();
            assert!(error.contains("unknown field"), "{error}");
        }
    }

    #[test]
    fn the_workbench_bridge_parses_and_can_be_validated() {
        let parse = |text: &str| Config::parse(text).map(|c| c.workbench.bridge.unwrap());
        let program = std::env::temp_dir().join("bridge.exe");
        let text = format!(
            "[workbench.bridge]\nexecutable = '{}'\nargs = [\"--device\", \"a b\"]\n",
            program.display()
        );
        let bridge = parse(&text).unwrap();
        bridge.validate().unwrap();
        assert_eq!(bridge.executable, program);
        assert_eq!(bridge.args, ["--device", "a b"]);
        let saved = format!("[workbench.bridge]\n{}", toml::to_string(&bridge).unwrap());
        assert_eq!(parse(&saved).unwrap(), bridge);

        let relative = parse("[workbench.bridge]\nexecutable = \"bridge.exe\"\n").unwrap();
        assert_eq!(relative.validate().unwrap_err().code, "BridgeConfigInvalid");
        assert!(Config::parse(&format!("{text}unknown = 1\n")).is_err());
    }

    /// A catalog of one bridge, `lab`, with only the required keys.
    fn bridge_catalog_text() -> String {
        format!(
            "[workbench.bridge_catalog]\nversion = 1\n\n\
             [[workbench.bridge_catalog.entries]]\nid = \"lab\"\nname = \"Lab bridge\"\n\n\
             [workbench.bridge_catalog.entries.config]\nexecutable = '{}'\n",
            std::env::temp_dir().join("lab.exe").display()
        )
    }

    #[test]
    fn the_bridge_catalog_is_optional_and_leaves_the_single_bridge_alone() {
        let program = std::env::temp_dir().join("bridge.exe");
        let single = format!(
            "[workbench.bridge]\nexecutable = '{}'\nargs = [\"--device\", \"a b\"]\n",
            program.display()
        );
        let old = Config::parse(&single).unwrap().workbench;
        assert!(old.bridge.is_some());
        assert!(old.bridge_catalog.is_none());

        let both = Config::parse(&format!("{single}\n{}", bridge_catalog_text()))
            .unwrap()
            .workbench;
        assert_eq!(both.bridge, old.bridge);
        assert_eq!(both.bridge_catalog.unwrap().entries.len(), 1);

        let only = Config::parse(&bridge_catalog_text()).unwrap().workbench;
        assert!(only.bridge.is_none());
        assert!(only.bridge_catalog.is_some());
    }

    #[test]
    fn the_bridge_catalog_fills_defaults_and_round_trips() {
        #[derive(serde::Serialize)]
        struct Workbench<'a> {
            bridge_catalog: &'a makingrest_wbcore::BridgeCatalog,
        }
        #[derive(serde::Serialize)]
        struct File<'a> {
            workbench: Workbench<'a>,
        }

        let parse = |text: &str| Config::parse(text).unwrap().workbench.bridge_catalog;
        let mut catalog = parse(&bridge_catalog_text()).unwrap();
        catalog.validate().unwrap();
        assert_eq!(catalog.version, makingrest_wbcore::BRIDGE_CATALOG_VERSION);
        let lab = &catalog.entries[0];
        assert_eq!((lab.id.as_str(), lab.name.as_str()), ("lab", "Lab bridge"));
        assert!(lab.config.args.is_empty());
        assert_eq!(lab.config.timeout_ms, 5_000);
        assert_eq!(lab.config.max_message_bytes, 16 * 1024 * 1024);

        let mut second = lab.clone();
        second.id = "lab-2".into();
        second.config.args = vec!["--device".into(), "a b".into()];
        second.config.timeout_ms = 9_000;
        second.config.max_message_bytes = 8_192;
        catalog.entries.push(second);
        catalog.validate().unwrap();
        let saved = toml::to_string(&File {
            workbench: Workbench {
                bridge_catalog: &catalog,
            },
        })
        .unwrap();
        assert_eq!(parse(&saved), Some(catalog));

        let empty = parse("[workbench.bridge_catalog]\nversion = 1\n").unwrap();
        assert!(empty.entries.is_empty());
        empty.validate().unwrap();
    }

    #[test]
    fn a_bad_bridge_catalog_parses_but_does_not_validate() {
        let text = bridge_catalog_text();
        let good = Config::parse(&text)
            .unwrap()
            .workbench
            .bridge_catalog
            .unwrap();
        let error = |from: &str, to: &str| {
            let changed = text.replace(from, to);
            assert_ne!(changed, text, "{from}");
            let config = Config::parse(&changed).unwrap();
            config
                .workbench
                .bridge_catalog
                .unwrap()
                .validate()
                .unwrap_err()
        };
        for (from, to) in [
            ("version = 1", "version = 0"),
            ("version = 1", "version = 2"),
            ("id = \"lab\"", "id = \"\""),
            ("id = \"lab\"", "id = \"Lab Bridge\""),
            ("id = \"lab\"", "id = \"../lab\""),
            ("name = \"Lab bridge\"", "name = \"  \""),
        ] {
            assert_eq!(error(from, to).code, "BridgeCatalogInvalid", "{to}");
        }

        let mut twice = good.clone();
        twice.entries.push(good.entries[0].clone());
        let duplicate = twice.validate().unwrap_err();
        assert_eq!(duplicate.code, "BridgeCatalogInvalid");
        assert!(duplicate.message.contains("more than once"));

        // Every entry's own settings are checked, and the failure names the entry.
        let mut nested = good.clone();
        let mut second = good.entries[0].clone();
        second.id = "second".into();
        second.config.timeout_ms = 0;
        nested.entries.push(second);
        let nested = nested.validate().unwrap_err();
        assert_eq!(nested.code, "BridgeConfigInvalid");
        assert!(nested.message.contains("`second`"), "{}", nested.message);
    }

    #[test]
    fn the_bridge_catalog_refuses_unknown_and_missing_keys() {
        let text = bridge_catalog_text();
        for (from, to) in [
            ("version = 1\n", "version = 1\nunknown = 1\n"),
            ("id = \"lab\"\n", "id = \"lab\"\nunknown = 1\n"),
            ("executable = ", "unknown = 1\nexecutable = "),
            ("version = 1\n", ""),
            ("id = \"lab\"\n", ""),
            ("name = \"Lab bridge\"\n", ""),
        ] {
            let changed = text.replace(from, to);
            assert_ne!(changed, text, "{from}");
            assert!(Config::parse(&changed).is_err(), "{changed}");
        }
    }
}
