//! Always-on analysis tools and the profile-driven workbench tool for runs.
//!
//! `re_*` tools are added to every run (filtered to the run's tool profile when there is
//! one). When the workbench is enabled, the `workbench` helper tool is added too and the
//! `ToolContext` carries the helper path, folders, mode, and profile it needs.

use makingrest_core::supervisor::SupervisorSettings;
use makingrest_memory::SqliteStore;
use makingrest_models::config::Config;
use makingrest_tools::{Toolbox, WorkbenchToolContext};
use makingrest_wbcore::{Mode, ProfileInputs, ToolProfile};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Resolves the profile inputs for a run from its mode, selected game profile, menu
/// template, visual goal, and control setting. Auto-detected session/target facts are
/// folded in later by the supervisor.
pub fn profile_inputs(
    memory: &SqliteStore,
    mode: Mode,
    game_id: Option<&str>,
    menu_template: bool,
    visual_goal: bool,
    allow_control: bool,
) -> ProfileInputs {
    makingrest_core::supervisor::profile_inputs(
        memory,
        mode,
        game_id,
        menu_template,
        visual_goal,
        allow_control,
    )
}

/// Builds the analysis tool configuration for one run. The persistent cache lives under
/// `<state_dir>/cache` and `[re]` supplies the optional Ghidra override, caps, timeouts,
/// and extra log folders.
pub fn re_config(
    config: &Config,
    state_dir: &Path,
    memory_db: Option<&Path>,
    run_dir: &Path,
    run_id: &str,
) -> makingrest_tools::re::ReConfig {
    let section = &config.re;
    let mut cfg = makingrest_tools::re::ReConfig::new(run_dir.join("re"));
    cfg.cache_dir = state_dir.join("cache");
    cfg.ghidra = section.ghidra.clone();
    if let Some(bytes) = section.max_output_bytes {
        cfg.max_output_bytes = bytes;
    }
    if let Some(secs) = section.call_timeout_secs {
        cfg.call_timeout = Duration::from_secs(secs.max(5));
    }
    if let Some(secs) = section.decompile_timeout_secs {
        cfg.decompile_timeout = Duration::from_secs(secs.max(5));
    }
    if let Some(secs) = section.open_timeout_secs {
        cfg.open_timeout = Duration::from_secs(secs.max(30));
    }
    cfg.log_dirs = section.log_dirs.clone();
    cfg.memory_db = memory_db.map(Path::to_path_buf);
    cfg.run_id = Some(run_id.to_string());
    cfg
}

/// Adds the full dual-capability analysis schema and, when the workbench is enabled,
/// the `workbench` tool. Dynamic profiles narrow guidance, never the offered RE schema.
#[allow(clippy::too_many_arguments)]
pub fn build_toolbox(
    toolbox: Toolbox,
    config: &Config,
    state_dir: &Path,
    profile: Option<&ToolProfile>,
    workbench_enabled: bool,
    memory_db: Option<&Path>,
    run_dir: &Path,
    run_id: &str,
) -> Toolbox {
    let kit = Arc::new(makingrest_tools::re::ReToolkit::new(re_config(
        config, state_dir, memory_db, run_dir, run_id,
    )));
    // Analysis schemas are deliberately stable for the whole run. Target discovery may
    // narrow guidance and profile events, but it must not invalidate tools already shown
    // to the model (or expose a different schema after resume).
    let toolbox = toolbox.with_re(kit);
    match (workbench_enabled, profile) {
        (true, Some(profile)) => toolbox.with_workbench(profile),
        _ => toolbox,
    }
}

/// Parses the hidden `--workbench-profile <json>` flag an executor receives from its
/// planner.
pub fn parse_profile_flag(text: &str) -> Result<ToolProfile, String> {
    serde_json::from_str::<ToolProfile>(text)
        .map_err(|e| format!("--workbench-profile is not a valid tool profile JSON: {e}"))
}

/// The helper context for `workbench` tool calls, when the workbench is enabled.
pub fn workbench_tool_context(
    state_dir: &Path,
    run_dir: &Path,
    settings: &SupervisorSettings,
    profile: &ToolProfile,
) -> Option<WorkbenchToolContext> {
    let wb = settings.workbench.as_ref()?;

    let helper = std::env::var_os("MAKINGREST_WB")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(crate::workbench_wb_path)
        .unwrap_or_else(|| PathBuf::from("makingrest-wb.exe"));
    Some(WorkbenchToolContext {
        helper,
        state_dir: state_dir.to_path_buf(),
        workbench_dir: wb
            .workbench_dir
            .clone()
            .unwrap_or_else(|| run_dir.join("workbench")),
        root: wb.root.clone().or_else(crate::workbench_payload_root),
        profile: profile.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_memory::{ReTarget, SqliteStore};
    use makingrest_models::ToolSpec;
    use makingrest_wbcore::{AntiCheatClass, EngineFamily, TargetKindHint, resolve};

    #[test]
    fn profile_inputs_read_the_game_profile() {
        let mut store = SqliteStore::in_memory().unwrap();
        let link = store
            .re_upsert_target_linked(
                &ReTarget {
                    hash: "ab".repeat(32),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: Some("x86_64".into()),
                    size: 10,
                },
                None,
            )
            .unwrap();
        let gid = link.game_id.unwrap();
        store
            .game_update(
                &gid,
                &makingrest_memory::GamePatch {
                    engine: Some("unity_il2cpp".into()),
                    anti_cheat: Some("kernel".into()),
                    preferred_mode: Some("dma".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let inputs = profile_inputs(&store, Mode::External, Some(&gid), true, true, true);
        assert_eq!(inputs.engine, Some(EngineFamily::UnityIl2Cpp));
        assert_eq!(inputs.anti_cheat, Some(AntiCheatClass::Kernel));
        assert_eq!(inputs.preferred_mode, Some(Mode::Dma));
        assert!(inputs.menu_template && inputs.visual_goal && inputs.allow_control);
        let profile = resolve(&inputs);
        assert_eq!(profile.re_tools.len(), 9);
        assert!(
            profile
                .capabilities
                .contains(&makingrest_wbcore::Capability::OverlayMenu)
        );
    }

    #[test]
    fn analysis_schemas_stay_dual_cap_across_unknown_managed_native_and_resume() {
        let state = tempfile::tempdir().unwrap();
        let run = state.path().join("run");
        let engines = [
            None,
            Some(EngineFamily::DotNet),
            Some(EngineFamily::UnityIl2Cpp),
            None,
            Some(EngineFamily::DotNet),
        ];
        for engine in engines {
            let profile = resolve(&ProfileInputs {
                engine,
                ..ProfileInputs::default()
            });
            let tools = build_toolbox(
                Toolbox::standard(),
                &Config::default(),
                state.path(),
                Some(&profile),
                false,
                None,
                &run,
                "run",
            );
            let specs = tools.specs();
            let re: Vec<_> = specs
                .iter()
                .filter(|spec| spec.name.starts_with("re_"))
                .collect();
            assert_eq!(re.len(), 9, "profile {profile:?}");
            let inspect = re.iter().find(|spec| spec.name == "re_inspect").unwrap();
            let views = inspect.parameters["properties"]["view"]["enum"]
                .as_array()
                .unwrap();
            for view in ["types", "native", "exports"] {
                assert!(views.iter().any(|v| v == view), "missing {view}");
            }
            let decompile = re.iter().find(|spec| spec.name == "re_decompile").unwrap();
            assert!(decompile.description.contains("Ghidra"));
            assert!(decompile.description.contains("dnSpyEx"));
        }
    }

    #[test]
    fn the_whole_tool_list_is_the_same_for_every_target() {
        let state = tempfile::tempdir().unwrap();
        let specs = |profile: &ToolProfile| {
            build_toolbox(
                Toolbox::standard(),
                &Config::default(),
                state.path(),
                Some(profile),
                true,
                None,
                &state.path().join("run"),
                "run",
            )
            .specs()
        };
        let unknown = specs(&resolve(&ProfileInputs::default()));
        assert!(unknown.iter().any(|spec| spec.name == "workbench"));
        for (engine, anti_cheat) in [
            (EngineFamily::DotNet, AntiCheatClass::Kernel),
            (EngineFamily::UnityMono, AntiCheatClass::UserMode),
            (EngineFamily::Unreal, AntiCheatClass::DmaAware),
        ] {
            let mut profile = resolve(&ProfileInputs {
                engine: Some(engine),
                anti_cheat: Some(anti_cheat),
                menu_template: true,
                ..ProfileInputs::default()
            });
            assert_eq!(specs(&profile), unknown);
            // A run stored by an older version kept a narrower list.
            profile.re_tools.clear();
            assert_eq!(specs(&profile), unknown);
        }
    }
    #[test]
    fn re_config_puts_the_cache_under_state_and_keeps_legacy_timeouts() {
        let mut config = Config::default();
        config.re.ghidra = Some(PathBuf::from("C:/ghidra"));
        config.re.decompile_timeout_secs = Some(30);
        config.re.max_output_bytes = Some(4096);
        config.re.log_dirs = vec![PathBuf::from("C:/logs")];
        config.re.install_dir = Some(PathBuf::from("C:/old/rea"));
        let cfg = re_config(
            &config,
            Path::new("state"),
            Some(Path::new("state/memory.db")),
            Path::new("state/runs/r1"),
            "r1",
        );
        assert_eq!(cfg.cache_dir, Path::new("state").join("cache"));
        assert_eq!(cfg.ghidra.as_deref(), Some(Path::new("C:/ghidra")));
        assert_eq!(cfg.max_output_bytes, 4096);
        assert_eq!(cfg.decompile_timeout, Duration::from_secs(30));
        assert_eq!(cfg.log_dirs, vec![PathBuf::from("C:/logs")]);
        assert_eq!(cfg.memory_db.as_deref(), Some(Path::new("state/memory.db")));
        assert_eq!(cfg.run_id.as_deref(), Some("r1"));
        assert_eq!(cfg.scratch_dir, Path::new("state/runs/r1/re"));
    }

    #[test]
    fn the_profile_flag_round_trips_and_bad_json_is_clear() {
        let profile = resolve(&ProfileInputs {
            mode: Mode::Dma,
            ..ProfileInputs::default()
        });
        let text = serde_json::to_string(&profile).unwrap();
        assert_eq!(parse_profile_flag(&text).unwrap(), profile);
        let err = parse_profile_flag("{bad").unwrap_err();
        assert!(err.contains("--workbench-profile"), "{err}");
    }

    const MODES: [Mode; 3] = [Mode::External, Mode::Internal, Mode::Dma];

    /// The tools a run with `profile` is offered, workbench included.
    fn offered(profile: &ToolProfile) -> Vec<ToolSpec> {
        let state = Path::new("state");
        build_toolbox(
            Toolbox::standard(),
            &Config::default(),
            state,
            Some(profile),
            true,
            None,
            &state.join("run"),
            "run",
        )
        .specs()
    }

    fn without_workbench(specs: &[ToolSpec]) -> Vec<&ToolSpec> {
        specs.iter().filter(|s| s.name != "workbench").collect()
    }

    /// Profiles of `mode` as a run gets them once an engine or target kind is hinted.
    fn hinted_profiles(mode: Mode) -> Vec<ToolProfile> {
        let engines = [
            EngineFamily::Unknown,
            EngineFamily::DotNet,
            EngineFamily::UnityMono,
            EngineFamily::UnityIl2Cpp,
            EngineFamily::Unreal,
            EngineFamily::Source,
            EngineFamily::Custom("inhouse".into()),
        ];
        let kinds = [
            TargetKindHint::NativePe,
            TargetKindHint::DotNet,
            TargetKindHint::UnityMono,
            TargetKindHint::UnityIl2Cpp,
            TargetKindHint::Unreal,
            TargetKindHint::Source,
        ];
        let hints = engines
            .into_iter()
            .map(|engine| (Some(engine), None))
            .chain(kinds.into_iter().map(|kind| (None, Some(kind))));
        hints
            .flat_map(|(engine, target_kind)| {
                [false, true].map(|choices| {
                    resolve(&ProfileInputs {
                        mode,
                        engine: engine.clone(),
                        target_kind,
                        anti_cheat: choices.then_some(AntiCheatClass::Kernel),
                        preferred_mode: choices.then_some(Mode::Dma),
                        menu_template: choices,
                        visual_goal: choices,
                        allow_control: choices,
                    })
                })
            })
            .collect()
    }

    /// Only external mode adds the `backend` family to those its profile lists.
    fn backend_family(mode: Mode) -> &'static str {
        if mode == Mode::External {
            ", backend"
        } else {
            ""
        }
    }

    #[test]
    fn hinted_and_stored_profiles_get_the_same_tools_in_every_mode() {
        let default = offered(&resolve(&ProfileInputs::default()));
        for mode in MODES {
            let unhinted = resolve(&ProfileInputs {
                mode,
                ..ProfileInputs::default()
            });
            let expected = offered(&unhinted);
            // Only the workbench tool speaks of the mode.
            assert_eq!(without_workbench(&expected), without_workbench(&default));
            let workbench = expected.iter().find(|s| s.name == "workbench").unwrap();
            let families = format!(
                "in {mode} mode. Argument quoting is shell-like (`\"two words\"` or `'two words'`). Allowed command families: {}{}.",
                unhinted.helper_commands.join(", "),
                backend_family(mode)
            );
            assert!(workbench.description.contains(&families), "{workbench:?}");

            for profile in hinted_profiles(mode) {
                assert_eq!(offered(&profile), expected, "{profile:?}");
                // An executor gets its profile as text.
                let text = serde_json::to_string(&profile).unwrap();
                let read = parse_profile_flag(&text).unwrap();
                assert_eq!(read, profile);
                assert_eq!(offered(&read), expected, "{profile:?}");
                // Older versions stored fewer analysis tools, down to none.
                for kept in [0, 1, 4] {
                    let mut old = serde_json::to_value(&profile).unwrap();
                    old["re_tools"].as_array_mut().unwrap().truncate(kept);
                    let old = parse_profile_flag(&old.to_string()).unwrap();
                    assert_eq!(old.re_tools.len(), kept);
                    assert_eq!(offered(&old), expected, "{old:?}");
                }
            }
        }
    }

    #[test]
    fn an_old_stored_profile_keeps_its_helper_families_and_gets_every_analysis_tool() {
        let default = offered(&resolve(&ProfileInputs::default()));
        for mode in MODES {
            let text = serde_json::json!({
                "schema": 1,
                "mode": mode.to_string(),
                "engine": "dot_net",
                "anti_cheat": "unknown",
                "target_kind": "dot_net",
                "capabilities": ["analysis_dotnet", "analysis_crash", "static_tools"],
                "re_tools": ["re_probe", "re_inspect", "re_decompile"],
                "helper_commands": ["target", "session", "build"],
                "notes": ["A stored note."],
            })
            .to_string();
            let old = parse_profile_flag(&text).unwrap();
            assert_eq!(old.engine, EngineFamily::DotNet);
            assert_eq!(old.target_kind, TargetKindHint::DotNet);
            let specs = offered(&old);
            assert_eq!(without_workbench(&specs), without_workbench(&default));
            let workbench = specs.iter().find(|s| s.name == "workbench").unwrap();
            let families = format!(
                "Allowed command families: target, session, build{}.",
                backend_family(mode)
            );
            assert!(workbench.description.contains(&families), "{workbench:?}");
        }
    }

    #[test]
    fn a_profile_stored_with_retired_names_gets_the_current_tools() {
        let stored: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../makingrest-wbcore/tests/fixtures/stored_profiles_2_0_7.json"
        ))
        .unwrap();
        for stored in stored {
            let read = parse_profile_flag(&stored.to_string()).unwrap();
            let current = resolve(&ProfileInputs {
                mode: read.mode,
                ..ProfileInputs::default()
            });
            assert_eq!(read.re_tools, current.re_tools);
            assert_eq!(read.helper_commands, current.helper_commands);
            assert_eq!(offered(&read), offered(&current), "{stored}");
        }
    }

    #[test]
    fn the_analysis_tools_are_offered_whole() {
        let specs = offered(&resolve(&ProfileInputs {
            engine: Some(EngineFamily::DotNet),
            ..ProfileInputs::default()
        }));
        let re: Vec<_> = specs
            .iter()
            .filter(|s| s.name.starts_with("re_"))
            .map(|s| (s.name.as_str(), s.description.as_str(), &s.parameters))
            .collect();
        let full = makingrest_tools::re::specs();
        let full: Vec<_> = full
            .iter()
            .map(|s| (s.name, s.description, &s.parameters))
            .collect();
        assert_eq!(re, full);

        let stable = [
            "re_probe",
            "re_inspect",
            "re_search",
            "re_decompile",
            "re_evidence",
            "re_crash_analyze",
            "re_crash_logs",
            "re_crash_correlate",
        ];
        let names: Vec<&str> = re
            .iter()
            .map(|(name, ..)| *name)
            .filter(|name| stable.contains(name))
            .collect();
        assert_eq!(names, stable);

        let spec = |name: &str| re.iter().find(|(n, ..)| *n == name).unwrap();
        for (name, at, values) in [
            (
                "re_inspect",
                "/properties/view/enum",
                "summary sections imports exports strings load_config resources entropy types native",
            ),
            (
                "re_search",
                "/properties/kind/enum",
                "strings symbols procedures instructions bytes",
            ),
            (
                "re_decompile",
                "/properties/view/enum",
                "pseudocode assembly callers callees",
            ),
            (
                "re_evidence",
                "/properties/kind/enum",
                "symbol struct offset finding note",
            ),
            (
                "re_evidence",
                "/properties/record/items/properties/kind/enum",
                "symbol struct offset finding note crash",
            ),
            (
                "re_evidence",
                "/properties/record/items/properties/status/enum",
                "observed inferred confirmed refuted diagnosed fixed wontfix",
            ),
            (
                "re_crash_logs",
                "/properties/sources/items/enum",
                "events dumps logs",
            ),
        ] {
            let values: Vec<&str> = values.split(' ').collect();
            let offered = spec(name).2.pointer(at);
            assert_eq!(offered, Some(&serde_json::json!(values)), "{name} {at}");
        }
        // The two tools that differ by target describe both kinds.
        for (name, parts) in [
            ("re_inspect", ["PE views", "On managed targets"]),
            ("re_decompile", ["capstone assembly", "dnSpyEx C#"]),
        ] {
            for part in parts {
                assert!(spec(name).1.contains(part), "{name}: {part}");
            }
        }
    }
}
