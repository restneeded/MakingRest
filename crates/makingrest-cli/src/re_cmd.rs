//! RE mode for runs: whether a run gets the reverse engineering tools, and building them.

use clap::Subcommand;
use makingrest_models::config::Config;
use makingrest_tools::Toolbox;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Subcommand, Debug)]
pub enum ReAction {
    /// Say whether REA is ready: Node.js, the installed and pinned versions, and the
    /// native engines found (Ghidra, IDA, Hopper, Kuna).
    Status {
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Config file to read instead of config.toml in the state folder.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Install or update the pinned REA (the rea-agents npm package) in the managed
    /// folder. Needs Node.js 20 or newer and access to the npm registry.
    Install {
        /// Print the final status as JSON, and npm's output only on failure.
        #[arg(long)]
        json: bool,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[cfg(feature = "re")]
pub fn cmd_re(action: ReAction) -> Result<ExitCode, String> {
    use makingrest_tools::re::setup;
    let (json, state_dir, config_flag, install) = match action {
        ReAction::Status {
            json,
            state_dir,
            config,
        } => (json, state_dir, config, false),
        ReAction::Install {
            json,
            state_dir,
            config,
        } => (json, state_dir, config, true),
    };
    let state_dir = crate::state_dir_or_default(state_dir)?;
    let (config, _) = crate::load_config(config_flag, &state_dir)?;
    let dir = install_dir(&config);
    let overrides = overrides(&config);
    let status = if install {
        if !json {
            println!(
                "installing {}@{} into {}",
                makingrest_tools::re::REA_PACKAGE,
                makingrest_tools::re::REA_VERSION,
                dir.display()
            );
        }
        let mut progress = |line: &str| {
            if !json && !line.trim().is_empty() {
                eprintln!("  {line}");
            }
        };
        setup::install(&dir, &overrides, &mut progress, &|| false)?
    } else {
        setup::status(&dir, &overrides)
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?
        );
    } else {
        print_status(&status);
    }
    Ok(if status.ready || !install {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(not(feature = "re"))]
pub fn cmd_re(_action: ReAction) -> Result<ExitCode, String> {
    Err("this build has no reverse engineering toolpack".into())
}

#[cfg(feature = "re")]
fn print_status(s: &makingrest_tools::re::setup::SetupStatus) {
    println!("REA {}", if s.ready { "ready" } else { "not ready" });
    let installed = s.installed.as_deref().unwrap_or("not installed");
    println!(
        "  install  {} ({installed}, pinned {})",
        s.install_dir.display(),
        s.pinned
    );
    match (&s.node, &s.node_version) {
        (Some(node), version) => println!(
            "  node     {} {}",
            node.display(),
            version.as_deref().unwrap_or("?")
        ),
        (None, _) => println!("  node     not found"),
    }
    let engines: Vec<String> = [
        ("ida", &s.ida),
        ("ghidra", &s.ghidra),
        ("hopper", &s.hopper),
        ("kuna", &s.kuna),
    ]
    .iter()
    .filter_map(|(name, path)| path.as_ref().map(|p| format!("{name} {}", p.display())))
    .collect();
    if engines.is_empty() {
        println!("  engines  none found");
    } else {
        println!("  engines  {}", engines.join(", "));
    }
    for problem in &s.problems {
        println!("  problem: {problem}");
    }
    for note in &s.notes {
        println!("  note: {note}");
    }
}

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

/// The managed REA folder: `[re] install_dir`, or the default under LOCALAPPDATA.
#[cfg(feature = "re")]
fn install_dir(config: &Config) -> PathBuf {
    config
        .re
        .install_dir
        .clone()
        .unwrap_or_else(makingrest_tools::re::default_install_dir)
}

/// Paths from `[re]` that override detection.
#[cfg(feature = "re")]
fn overrides(config: &Config) -> makingrest_tools::re::Overrides {
    let section = &config.re;
    makingrest_tools::re::Overrides {
        node: section.node.clone(),
        ghidra: section.ghidra.clone(),
        ida: section.ida.clone(),
        hopper: section.hopper.clone(),
        kuna: section.kuna.clone(),
    }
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
    cfg.install_dir = install_dir(config);
    cfg.overrides = overrides(config);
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
    fn the_re_subcommands_parse() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrapper {
            #[command(subcommand)]
            action: ReAction,
        }
        let w = Wrapper::try_parse_from(["re", "install", "--json"]).unwrap();
        assert!(matches!(w.action, ReAction::Install { json: true, .. }));
        let w = Wrapper::try_parse_from(["re", "status"]).unwrap();
        assert!(matches!(w.action, ReAction::Status { json: false, .. }));
    }

    #[cfg(feature = "re")]
    #[test]
    fn status_reads_the_configured_install_folder_without_changing_it() {
        let dir = tempfile::tempdir().unwrap();
        let rea = dir.path().join("tools").join("rea");
        std::fs::write(
            dir.path().join("config.toml"),
            format!("[re]\ninstall_dir = {:?}\n", rea.display().to_string()),
        )
        .unwrap();
        let code = cmd_re(ReAction::Status {
            json: true,
            state_dir: Some(dir.path().to_path_buf()),
            config: None,
        })
        .unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(!rea.exists());
    }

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
