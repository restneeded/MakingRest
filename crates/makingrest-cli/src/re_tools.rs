//! Always-on analysis tools and the profile-driven workbench tool for runs.
//!
//! `re_*` tools are added to every run (filtered to the run's tool profile when there is
//! one). When the workbench is enabled, the `workbench` helper tool is added too and the
//! `ToolContext` carries the helper path, folders, mode, and profile it needs.

use makingrest_core::supervisor::SupervisorSettings;
use makingrest_memory::SqliteStore;
use makingrest_models::config::Config;
use makingrest_tools::{Toolbox, WorkbenchToolContext};
use makingrest_wbcore::{AntiCheatClass, EngineFamily, Mode, ProfileInputs, ToolProfile};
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
    let mut inputs = ProfileInputs {
        mode,
        menu_template,
        visual_goal,
        allow_control,
        ..ProfileInputs::default()
    };
    if let Some(gid) = game_id.filter(|g| !g.eq_ignore_ascii_case("none") && !g.is_empty())
        && let Ok(Some(game)) = memory.game_profile(gid)
    {
        if let Some(engine) = game
            .engine
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            inputs.engine = Some(EngineFamily::parse(engine));
        }
        if let Some(anti_cheat) = game.anti_cheat.as_deref() {
            inputs.anti_cheat = AntiCheatClass::parse(anti_cheat);
        }
        if let Some(preferred) = game.preferred_mode.as_deref() {
            inputs.preferred_mode = preferred.parse::<Mode>().ok();
        }
    }
    inputs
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

/// Adds the analysis tools (profile-filtered when a profile is known) and, when the
/// workbench is enabled, the `workbench` tool.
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
    let toolbox = match profile {
        Some(profile) => toolbox.with_re_profile(kit, profile),
        None => toolbox.with_re(kit),
    };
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
    use makingrest_wbcore::resolve;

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
}
