//! The run defaults the Settings screen edits. They live in config.toml, in the top level
//! `default_model`, the `[run]` section, `[compaction]`, `[memory]`, and `[workbench]`, so the CLI and
//! the app start runs the same way. Saving edits the file in place and keeps everything else in it,
//! comments included. Legacy `[re]` keys are left as they are.

use crate::backend::{config_path, load_config};
use makingrest_core::MemoryBudgets;
use makingrest_models::Effort;
use makingrest_models::config::{Config, MemorySection};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use toml_edit::{Array, DocumentMut, Table, value};

/// The budget picker's scale for each level, against the normal budgets.
const BUDGET_LEVELS: [(&str, f64); 3] = [("low", 0.5), ("normal", 1.0), ("high", 1.5)];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Defaults {
    pub model: Option<String>,
    /// The executor a Multi-model run starts with, from `[roles] executor`. Only a saved
    /// choice: a run uses one model unless it asks for Multi-model.
    pub executor: Option<String>,
    /// How hard the run's model thinks, from `[roles] planner_effort`: low, medium, high,
    /// xhigh, or max. None leaves it to the model and provider entries.
    pub effort: Option<String>,
    /// How hard the executor thinks, from `[roles] executor_effort`.
    pub executor_effort: Option<String>,
    pub allow_control: bool,
    pub apps: Vec<String>,
    pub windows: Vec<String>,
    pub full_desktop: bool,
    pub checks: Vec<String>,
    pub visual_checks: Vec<String>,
    pub max_steps: Option<u32>,
    pub max_time: Option<String>,
    pub git_checkpoints: bool,
    pub compact_at: Option<u64>,
    /// early, normal, or patient.
    pub when_stuck: String,
    /// primary, all, or a stable monitor id.
    pub monitor: String,
    /// Keep web_search and web_fetch away from the model. Research is on by default.
    pub no_research: bool,
    /// Keep the git tools and `github` away from the model. On by default.
    pub no_git: bool,
    /// Let runs push branches and write to GitHub. Off by default.
    pub github_writes: bool,
    /// Use memory at all. On by default.
    pub memory_enabled: bool,
    /// off, rules, balanced, or model.
    pub memory_curate: String,
    pub capture_self_admissions: bool,
    pub capture_corrections: bool,
    pub capture_wins: bool,
    /// Read the project's manifests into memory on its first run and when they change,
    /// from `[memory] scan_project`. On by default.
    pub scan_project: bool,
    /// low, normal, or high, which scale all five budgets, or custom when the file has
    /// numbers of its own. Saving custom leaves the numbers alone.
    pub memory_budget: String,
    /// Default cheat mode from `[workbench] mode`: external, internal, or dma.
    pub workbench_mode: String,
    /// Read only, from `[workbench] enabled` and `[dma] transport` and `launch`: a DMA run
    /// goes through the paired agent, so its game and screen are on the paired PC. Saving
    /// leaves the file alone for it.
    pub dma_paired: bool,
}

impl Default for Defaults {
    fn default() -> Self {
        Defaults {
            model: None,
            executor: None,
            effort: None,
            executor_effort: None,
            allow_control: false,
            apps: Vec::new(),
            windows: Vec::new(),
            full_desktop: false,
            checks: Vec::new(),
            visual_checks: Vec::new(),
            max_steps: None,
            max_time: None,
            git_checkpoints: false,
            compact_at: None,
            when_stuck: "normal".into(),
            monitor: "primary".into(),
            no_research: false,
            no_git: false,
            github_writes: false,
            memory_enabled: true,
            memory_curate: "balanced".into(),
            capture_self_admissions: true,
            capture_corrections: true,
            capture_wins: true,
            scan_project: true,
            memory_budget: "normal".into(),
            workbench_mode: "external".into(),
            dma_paired: true,
        }
    }
}

/// The five budgets at a picker level.
fn scaled_budgets(scale: f64) -> [usize; 5] {
    let b = MemoryBudgets::default();
    [b.start, b.step, b.stuck, b.compaction, b.run].map(|n| (n as f64 * scale).round() as usize)
}

/// The five budget keys of `[memory]`, in the order `scaled_budgets` returns them.
const BUDGET_KEYS: [&str; 5] = [
    "start_budget",
    "step_budget",
    "stuck_budget",
    "compaction_budget",
    "run_budget",
];

/// Which picker level the file's budgets match: normal when none are set, custom when
/// they match no level.
fn budget_level(memory: &MemorySection) -> String {
    let set = [
        memory.start_budget,
        memory.step_budget,
        memory.stuck_budget,
        memory.compaction_budget,
        memory.run_budget,
    ];
    if set.iter().all(Option::is_none) {
        return "normal".into();
    }
    let normal = scaled_budgets(1.0);
    let filled: Vec<usize> = set
        .iter()
        .zip(normal)
        .map(|(value, n)| value.unwrap_or(n))
        .collect();
    BUDGET_LEVELS
        .iter()
        .find(|(_, scale)| filled == scaled_budgets(*scale))
        .map_or_else(|| "custom".into(), |(name, _)| (*name).to_string())
}

pub fn read(state_dir: &Path) -> Result<Defaults, String> {
    let config = load_config(state_dir)?;
    let run = config.run;
    Ok(Defaults {
        model: config.default_model,
        executor: config.roles.executor,
        effort: config.roles.planner_effort.map(|e| e.as_str().to_string()),
        executor_effort: config.roles.executor_effort.map(|e| e.as_str().to_string()),
        allow_control: run.allow_control.unwrap_or(false),
        apps: run.apps,
        windows: run.windows,
        full_desktop: run.full_desktop.unwrap_or(false),
        checks: run.checks,
        visual_checks: run.visual_checks,
        max_steps: run.max_steps,
        max_time: run.max_time,
        git_checkpoints: run.git_checkpoints.unwrap_or(false),
        compact_at: config.compaction.compact_at,
        when_stuck: run.when_stuck.unwrap_or_else(|| "normal".into()),
        monitor: run
            .monitor
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "primary".into()),
        no_research: run.research == Some(false),
        no_git: run.git == Some(false),
        github_writes: run.github_writes == Some(true),
        memory_enabled: config.memory.enabled != Some(false),
        memory_curate: config
            .memory
            .curate
            .clone()
            .unwrap_or_else(|| "balanced".into()),
        capture_self_admissions: config.memory.capture_self_admissions != Some(false),
        capture_corrections: config.memory.capture_corrections != Some(false),
        capture_wins: config.memory.capture_wins != Some(false),
        scan_project: config.memory.scan_project != Some(false),
        memory_budget: budget_level(&config.memory),
        workbench_mode: config
            .workbench
            .mode
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "external".into()),
        // As the CLI decides it for a run: the agent transport and the paired launch are the
        // defaults when the file names neither.
        dma_paired: config.workbench.enabled != Some(false)
            && config
                .dma
                .transport
                .as_deref()
                .is_none_or(|t| t.eq_ignore_ascii_case("agent"))
            && config
                .dma
                .launch
                .as_deref()
                .is_none_or(|l| l.eq_ignore_ascii_case("paired")),
    })
}

fn section<'a>(doc: &'a mut DocumentMut, name: &str) -> Result<&'a mut Table, String> {
    if doc.get(name).is_none() {
        doc[name] = toml_edit::table();
    }
    doc[name].as_table_mut().ok_or_else(|| {
        format!("[{name}] in config.toml is not a plain table, so it was left alone")
    })
}

fn set_str(table: &mut Table, key: &str, text: Option<&str>) {
    match text.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => table[key] = value(t),
        None => {
            table.remove(key);
        }
    }
}

fn set_int(table: &mut Table, key: &str, number: Option<u64>) {
    match number {
        Some(n) => table[key] = value(n as i64),
        None => {
            table.remove(key);
        }
    }
}

/// Writes a flag only when it is on, so the file stays short.
fn set_flag(table: &mut Table, key: &str, on: bool) {
    if on {
        table[key] = value(true);
    } else {
        table.remove(key);
    }
}

fn set_list(table: &mut Table, key: &str, items: &[String]) {
    let items: Vec<&str> = items
        .iter()
        .map(|i| i.trim())
        .filter(|i| !i.is_empty())
        .collect();
    if items.is_empty() {
        table.remove(key);
    } else {
        let mut array = Array::new();
        for item in items {
            array.push(item);
        }
        table[key] = value(array);
    }
}

/// The new text of config.toml with these defaults, checked by the CLI's own parser.
pub fn apply(raw: &str, d: &Defaults) -> Result<String, String> {
    let mut doc: DocumentMut = raw
        .parse()
        .map_err(|e| format!("config.toml could not be read, so nothing was changed: {e}"))?;
    set_str(doc.as_table_mut(), "default_model", d.model.as_deref());
    {
        let run = section(&mut doc, "run")?;
        set_flag(run, "allow_control", d.allow_control);
        set_list(run, "apps", &d.apps);
        set_list(run, "windows", &d.windows);
        set_flag(run, "full_desktop", d.full_desktop);
        set_list(run, "checks", &d.checks);
        set_list(run, "visual_checks", &d.visual_checks);
        set_int(run, "max_steps", d.max_steps.map(u64::from));
        set_str(run, "max_time", d.max_time.as_deref());
        set_flag(run, "git_checkpoints", d.git_checkpoints);
        // Research is on unless the file says false, so only the off state is written.
        if d.no_research {
            run["research"] = value(false);
        } else {
            run.remove("research");
        }
        // Git is on unless the file says false, so only the off state is written.
        if d.no_git {
            run["git"] = value(false);
        } else {
            run.remove("git");
        }
        set_flag(run, "github_writes", d.github_writes);
        let stuck = d.when_stuck.trim();
        set_str(run, "when_stuck", (stuck != "normal").then_some(stuck));
        let monitor = d.monitor.trim();
        set_str(
            run,
            "monitor",
            (!monitor.is_empty() && monitor != "primary").then_some(monitor),
        );
    }
    set_int(section(&mut doc, "compaction")?, "compact_at", d.compact_at);
    {
        let roles = section(&mut doc, "roles")?;
        set_str(roles, "executor", d.executor.as_deref());
        for (key, effort) in [
            ("planner_effort", &d.effort),
            ("executor_effort", &d.executor_effort),
        ] {
            let effort = effort.as_deref().map(str::trim).filter(|e| !e.is_empty());
            if let Some(e) = effort
                && Effort::parse(e).is_none()
            {
                return Err(format!(
                    "Effort must be low, medium, high, xhigh, or max, not `{e}`."
                ));
            }
            set_str(
                roles,
                key,
                effort.map(|e| Effort::parse(e).unwrap().as_str()),
            );
        }
    }
    {
        let memory = section(&mut doc, "memory")?;
        // Memory, capture, and curation are on by default, so only the off states are
        // written.
        let off = |table: &mut Table, key: &str, on: bool| {
            if on {
                table.remove(key);
            } else {
                table[key] = value(false);
            }
        };
        off(memory, "enabled", d.memory_enabled);
        off(memory, "capture_self_admissions", d.capture_self_admissions);
        off(memory, "capture_corrections", d.capture_corrections);
        off(memory, "capture_wins", d.capture_wins);
        off(memory, "scan_project", d.scan_project);
        let curate = d.memory_curate.trim();
        if !matches!(curate, "off" | "rules" | "balanced" | "model") {
            return Err(format!(
                "Curation must be off, rules, balanced, or model, not `{curate}`."
            ));
        }
        set_str(memory, "curate", (curate != "balanced").then_some(curate));
        match d.memory_budget.as_str() {
            "custom" => {}
            level => {
                let Some((_, scale)) = BUDGET_LEVELS.iter().find(|(name, _)| *name == level) else {
                    return Err(format!(
                        "The memory budget must be low, normal, or high, not `{level}`."
                    ));
                };
                let numbers = scaled_budgets(*scale);
                for (key, n) in BUDGET_KEYS.iter().zip(numbers) {
                    set_int(memory, key, (level != "normal").then_some(n as u64));
                }
            }
        }
    }
    // Legacy `[re]` keys are left as they are; only `mode` is the Settings screen's in
    // the workbench section.
    {
        let mode = d.workbench_mode.trim();
        if !matches!(mode, "" | "external" | "internal" | "dma") {
            return Err(format!(
                "Cheat mode must be external, internal, or dma, not `{mode}`."
            ));
        }
        set_str(
            section(&mut doc, "workbench")?,
            "mode",
            (mode != "external" && !mode.is_empty()).then_some(mode),
        );
    }
    for name in ["run", "compaction", "memory", "roles", "re", "workbench"] {
        if doc
            .get(name)
            .and_then(|i| i.as_table())
            .is_some_and(Table::is_empty)
        {
            doc.remove(name);
        }
    }
    let text = doc.to_string();
    Config::parse(&text).map_err(|e| e.to_string())?;
    Ok(text)
}

pub fn save(state_dir: &Path, d: &Defaults) -> Result<Defaults, String> {
    let (path, _) = config_path(state_dir);
    let raw = fs::read_to_string(&path).unwrap_or_default();
    let text = apply(&raw, d)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    fs::write(&path, text).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    read(state_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_written_into_the_existing_file() {
        let raw = "# my notes\ndefault_model = \"ollama:llama3.2\"\n\n[providers.work]\nkind = \"openai_compat\"\nbase_url = \"http://localhost:1234/v1\"\n";
        let d = Defaults {
            model: Some("openrouter:google/gemma-4-31b-it:free".into()),
            allow_control: true,
            apps: vec!["notepad.exe".into(), " ".into()],
            checks: vec!["cargo test".into()],
            max_time: Some("20m".into()),
            compact_at: Some(128_000),
            when_stuck: "patient".into(),
            ..Default::default()
        };
        let text = apply(raw, &d).unwrap();
        assert!(text.contains("# my notes"));
        assert!(text.contains("[providers.work]"));
        let config = Config::parse(&text).unwrap();
        assert_eq!(
            config.default_model.as_deref(),
            Some("openrouter:google/gemma-4-31b-it:free")
        );
        assert_eq!(config.run.allow_control, Some(true));
        assert_eq!(config.run.apps, ["notepad.exe"]);
        assert_eq!(config.run.checks, ["cargo test"]);
        assert_eq!(config.run.when_stuck.as_deref(), Some("patient"));
        assert_eq!(config.compaction.compact_at, Some(128_000));

        let cleared = Defaults {
            when_stuck: "normal".into(),
            ..Default::default()
        };
        let back = apply(&text, &cleared).unwrap();
        let config = Config::parse(&back).unwrap();
        assert!(config.default_model.is_none());
        assert_eq!(config.run, Default::default());
        assert!(!back.contains("[run]"));
        assert!(back.contains("[providers.work]"));
    }

    #[test]
    fn git_is_on_and_github_writes_off_unless_the_file_says_otherwise() {
        let plain = Defaults::default();
        let text = apply("", &plain).unwrap();
        assert!(
            !text.contains("git =") && !text.contains("github_writes"),
            "{text}"
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!((config.run.git, config.run.github_writes), (None, None));
        let changed = Defaults {
            no_git: true,
            github_writes: true,
            ..Default::default()
        };
        let config = Config::parse(&apply("", &changed).unwrap()).unwrap();
        assert_eq!(
            (config.run.git, config.run.github_writes),
            (Some(false), Some(true))
        );
        let dir = tempfile::tempdir().unwrap();
        let saved = save(dir.path(), &changed).unwrap();
        assert!(saved.no_git && saved.github_writes);
        let back = save(dir.path(), &plain).unwrap();
        assert!(!back.no_git && !back.github_writes);
    }

    #[test]
    fn research_is_on_unless_the_file_turns_it_off() {
        let on = Defaults::default();
        let text = apply("", &on).unwrap();
        assert!(!text.contains("research"));
        assert_eq!(Config::parse(&text).unwrap().run.research, None);
        let off = Defaults {
            no_research: true,
            ..Default::default()
        };
        let text = apply("", &off).unwrap();
        assert_eq!(Config::parse(&text).unwrap().run.research, Some(false));
        let dir = tempfile::tempdir().unwrap();
        assert!(save(dir.path(), &off).unwrap().no_research);
        assert!(!save(dir.path(), &on).unwrap().no_research);
    }

    #[test]
    fn memory_settings_write_only_what_differs_and_read_back() {
        let raw = "[memory]\npath = \"mem.db\"\n";
        let d = Defaults {
            memory_curate: "rules".into(),
            capture_wins: false,
            memory_budget: "low".into(),
            ..Default::default()
        };
        let text = apply(raw, &d).unwrap();
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.memory.path.as_deref(), Some(Path::new("mem.db")));
        assert_eq!(config.memory.curate.as_deref(), Some("rules"));
        assert_eq!(config.memory.capture_wins, Some(false));
        assert_eq!(config.memory.capture_corrections, None);
        assert_eq!(config.memory.enabled, None);
        assert_eq!(config.memory.start_budget, Some(600));
        assert_eq!(config.memory.run_budget, Some(6000));
        assert_eq!(budget_level(&config.memory), "low");

        let high = apply(
            &text,
            &Defaults {
                memory_budget: "high".into(),
                memory_enabled: false,
                ..Default::default()
            },
        )
        .unwrap();
        let config = Config::parse(&high).unwrap();
        assert_eq!(config.memory.enabled, Some(false));
        assert_eq!(config.memory.compaction_budget, Some(2250));
        assert_eq!(config.memory.curate, None);
        assert_eq!(budget_level(&config.memory), "high");

        let custom = "[memory]\nstart_budget = 900\n";
        assert_eq!(
            budget_level(&Config::parse(custom).unwrap().memory),
            "custom"
        );
        let kept = apply(
            custom,
            &Defaults {
                memory_budget: "custom".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(Config::parse(&kept).unwrap().memory.start_budget, Some(900));

        let back = apply(&high, &Defaults::default()).unwrap();
        assert_eq!(
            back.trim(),
            "[memory]
path = \"mem.db\"",
            "{back}"
        );
        assert!(
            apply(
                "",
                &Defaults {
                    memory_curate: "lots".into(),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            apply(
                "",
                &Defaults {
                    memory_budget: "huge".into(),
                    ..Default::default()
                }
            )
            .is_err()
        );

        let dir = tempfile::tempdir().unwrap();
        let saved = save(dir.path(), &d).unwrap();
        assert_eq!(saved.memory_curate, "rules");
        assert!(!saved.capture_wins);
        assert!(saved.scan_project);
        let no_scan = Defaults {
            scan_project: false,
            ..Default::default()
        };
        let text = apply("", &no_scan).unwrap();
        assert_eq!(
            Config::parse(&text).unwrap().memory.scan_project,
            Some(false)
        );
        assert!(!save(dir.path(), &no_scan).unwrap().scan_project);
        assert_eq!(saved.memory_budget, "low");
    }

    #[test]
    fn effort_for_each_model_writes_its_role_key_and_reads_back() {
        let raw = "[roles]\nexecutor = \"venice:venice-uncensored-1-2\"\n";
        let d = Defaults {
            executor: Some("venice:venice-uncensored-1-2".into()),
            effort: Some("High".into()),
            executor_effort: Some("low".into()),
            ..Default::default()
        };
        let text = apply(raw, &d).unwrap();
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.roles.planner_effort, Some(Effort::High));
        assert_eq!(config.roles.executor_effort, Some(Effort::Low));

        let dir = tempfile::tempdir().unwrap();
        let saved = save(dir.path(), &d).unwrap();
        assert_eq!(saved.effort.as_deref(), Some("high"));
        assert_eq!(saved.executor_effort.as_deref(), Some("low"));

        // The model's own default writes nothing.
        let cleared = apply(
            &text,
            &Defaults {
                executor: d.executor.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let config = Config::parse(&cleared).unwrap();
        assert_eq!(config.roles.planner_effort, None);
        assert_eq!(config.roles.executor_effort, None);

        let bad = Defaults {
            effort: Some("extreme".into()),
            ..Default::default()
        };
        assert!(apply("", &bad).unwrap_err().contains("extreme"));
    }

    #[test]
    fn a_saved_executor_is_kept_when_other_settings_change() {
        let dir = tempfile::tempdir().unwrap();
        let raw =
            "[roles]\nexecutor = \"venice:venice-uncensored-1-2\"\nplanner_effort = \"high\"\n";
        fs::write(config_path(dir.path()).0, raw).unwrap();
        let old = read(dir.path()).unwrap();
        assert_eq!(
            old.executor.as_deref(),
            Some("venice:venice-uncensored-1-2")
        );
        let saved = save(
            dir.path(),
            &Defaults {
                max_steps: Some(20),
                ..old.clone()
            },
        )
        .unwrap();
        assert_eq!(saved.executor, old.executor);
        assert_eq!(saved.effort.as_deref(), Some("high"));
        // The effort is for the run's model, so it stays when the executor goes.
        let alone = save(
            dir.path(),
            &Defaults {
                executor: None,
                ..saved
            },
        )
        .unwrap();
        assert_eq!(alone.executor, None);
        assert_eq!(alone.effort.as_deref(), Some("high"));
    }

    #[test]
    fn defaults_leave_existing_re_keys_alone() {
        let raw = "[re]\nenabled = true\nmax_output_bytes = 8192\n";
        let text = apply(raw, &Defaults::default()).unwrap();
        let config = Config::parse(&text).unwrap();
        // Existing keys stay readable and untouched; no new `enabled` is written.
        assert_eq!(config.re.enabled, Some(true));
        assert_eq!(config.re.max_output_bytes, Some(8192));
        // With nothing in it, the section goes away.
        assert!(!apply("", &Defaults::default()).unwrap().contains("[re]"));
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            save(dir.path(), &Defaults::default()).unwrap(),
            Defaults::default()
        );
    }

    #[test]
    fn workbench_mode_writes_only_mode_and_keeps_other_workbench_keys() {
        let raw = "[workbench]\nmode = \"internal\"\nenabled = false\n";
        let dma = Defaults {
            workbench_mode: "dma".into(),
            ..Default::default()
        };
        let text = apply(raw, &dma).unwrap();
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.workbench.mode.as_deref(), Some("dma"));
        assert_eq!(config.workbench.enabled, Some(false));

        let external = Defaults {
            workbench_mode: "external".into(),
            ..Default::default()
        };
        let text = apply(raw, &external).unwrap();
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.workbench.mode, None);
        assert_eq!(config.workbench.enabled, Some(false));

        let invalid = Defaults {
            workbench_mode: "odd".into(),
            ..Default::default()
        };
        assert!(apply(raw, &invalid).unwrap_err().contains("Cheat mode"));

        let dir = tempfile::tempdir().unwrap();
        let saved = save(dir.path(), &dma).unwrap();
        assert_eq!(saved.workbench_mode, "dma");
    }

    #[test]
    fn dma_through_the_paired_agent_is_read_from_the_file_and_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let read_with = |raw: &str| {
            fs::write(config_path(dir.path()).0, raw).unwrap();
            read(dir.path()).unwrap().dma_paired
        };
        assert!(read_with(""));
        assert!(read_with(
            "[dma]\ntransport = \"Agent\"\nlaunch = \"paired\"\n"
        ));
        assert!(!read_with("[dma]\ntransport = \"memprocfs\"\n"));
        assert!(!read_with("[dma]\nlaunch = \"local\"\n"));
        assert!(!read_with("[workbench]\nenabled = false\n"));
        // Saving does not write it, whatever the window sends back.
        let raw = "[dma]\ntransport = \"memprocfs\"\n";
        let text = apply(
            raw,
            &Defaults {
                dma_paired: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            Config::parse(&text).unwrap().dma.transport.as_deref(),
            Some("memprocfs")
        );
        assert!(!text.contains("dma_paired"));
    }

    #[test]
    fn saving_creates_the_file_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let d = Defaults {
            git_checkpoints: true,
            max_steps: Some(20),
            when_stuck: "early".into(),
            ..Default::default()
        };
        let saved = save(dir.path(), &d).unwrap();
        assert!(saved.git_checkpoints);
        assert_eq!(saved.max_steps, Some(20));
        assert_eq!(saved.when_stuck, "early");
    }
}
