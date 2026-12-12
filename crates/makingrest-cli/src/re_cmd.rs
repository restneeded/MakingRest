//! RE mode for runs: whether a run gets the reverse engineering tools, and building them.

use makingrest_models::config::Config;
use makingrest_tools::Toolbox;
use std::path::Path;

/// Whether a run is in RE mode: `--re` or `--no-re`, else `[re] enabled`. A build without
/// the toolpack says so and runs without it.
pub fn wanted(on: bool, off: bool, config: &Config) -> bool {
    let asked = on || (!off && config.re.enabled.unwrap_or(false));
    if asked && !cfg!(feature = "re") {
        eprintln!("this build has no reverse engineering toolpack, so RE mode is off");
        return false;
    }
    asked
}

/// The tools for a run in RE mode. Large results go to `<run folder>/re`, and the
/// evidence index lives in the memory database, which the run's executors share.
#[cfg(feature = "re")]
pub fn add_tools(
    toolbox: Toolbox,
    config: &Config,
    re: bool,
    memory_db: Option<&Path>,
    run_dir: &Path,
    run_id: &str,
) -> Toolbox {
    if !re {
        return toolbox;
    }
    let kit = makingrest_tools::re::ReToolkit::new(re_config(config, memory_db, run_dir, run_id));
    toolbox.with_re(std::sync::Arc::new(kit))
}

#[cfg(not(feature = "re"))]
pub fn add_tools(
    toolbox: Toolbox,
    _config: &Config,
    _re: bool,
    _memory_db: Option<&Path>,
    _run_dir: &Path,
    _run_id: &str,
) -> Toolbox {
    toolbox
}

#[cfg(feature = "re")]
pub fn re_config(
    config: &Config,
    memory_db: Option<&Path>,
    run_dir: &Path,
    run_id: &str,
) -> makingrest_tools::re::ReConfig {
    let section = &config.re;
    let mut cfg = makingrest_tools::re::ReConfig::new(run_dir.join("re"));
    if let Some(dir) = &section.install_dir {
        cfg.install_dir = dir.clone();
    }
    cfg.overrides = makingrest_tools::re::Overrides {
        node: section.node.clone(),
        ghidra: section.ghidra.clone(),
        ida: section.ida.clone(),
        hopper: section.hopper.clone(),
        kuna: section.kuna.clone(),
    };
    if let Some(bytes) = section.max_output_bytes {
        cfg.max_output_bytes = bytes;
    }
    if let Some(secs) = section.call_timeout_secs {
        cfg.call_timeout = std::time::Duration::from_secs(secs.max(5));
    }
    cfg.server_side_families = section.server_side_families.unwrap_or(false);
    cfg.log_dirs = section.log_dirs.clone();
    cfg.memory_db = memory_db.map(Path::to_path_buf);
    cfg.run_id = Some(run_id.to_string());
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_wins_over_the_config() {
        let mut config = Config::default();
        assert!(!wanted(false, false, &config));
        assert!(wanted(true, false, &config));
        config.re.enabled = Some(true);
        assert!(wanted(false, false, &config));
        assert!(!wanted(false, true, &config));
    }

    #[cfg(feature = "re")]
    #[test]
    fn re_mode_adds_the_tools_and_normal_runs_stay_lean() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default();
        let plain = add_tools(Toolbox::standard(), &config, false, None, dir.path(), "r1");
        assert!(!plain.names().iter().any(|n| n.starts_with("re_")));
        let re = add_tools(Toolbox::standard(), &config, true, None, dir.path(), "r1");
        assert!(re.names().contains(&"re_probe"));
        assert!(re.names().contains(&"re_crash_analyze"));
        assert!(re.names().contains(&"re_crash_correlate"));
    }
}
