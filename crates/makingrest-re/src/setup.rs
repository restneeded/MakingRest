//! Getting REA ready on this machine: Node.js, the pinned `rea-agents` package in the
//! managed folder, and the native engines REA can drive.
//!
//! One install sets up everything reverse engineering needs, all inside MakingRest's
//! tools folder: REA from npm, plus the pinned components in [`crate::components`] that
//! the machine lacks (a portable Node.js, and Ghidra with its JDK when no native engine
//! is found). They are fetched on first enable rather than shipped in the installer,
//! which keeps it small. Each install goes to a staging folder first and replaces the
//! old one only when it is complete, so a failed or cancelled install leaves the working
//! one in place.

use crate::backends::{self, Backends, Overrides};
use crate::components::{self, Component};
use crate::{REA_PACKAGE, REA_VERSION};
use serde::Serialize;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The oldest Node.js major version REA runs on.
pub const MIN_NODE_MAJOR: u32 = 20;
/// The longest an install may take.
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// What is ready and what is missing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetupStatus {
    /// Node.js is new enough and REA is installed, so the REA tools can start.
    pub ready: bool,
    pub install_dir: PathBuf,
    /// The version MakingRest pins and installs.
    pub pinned: String,
    /// The version in the managed folder, if any.
    pub installed: Option<String>,
    pub update_available: bool,
    pub node: Option<PathBuf>,
    pub node_version: Option<String>,
    pub node_ok: bool,
    /// How npm will be run, when it can be.
    pub npm: Option<String>,
    pub ghidra: Option<PathBuf>,
    pub ida: Option<PathBuf>,
    pub hopper: Option<PathBuf>,
    pub kuna: Option<PathBuf>,
    /// The engine REA will use for native code.
    pub engine: Option<String>,
    /// The JDK Ghidra runs on.
    pub java_home: Option<PathBuf>,
    /// Where MakingRest keeps REA and the components it installs.
    pub tools_dir: PathBuf,
    /// The pinned components, and which ones an install would add.
    pub components: Vec<ComponentState>,
    /// What stops REA from being ready, in plain words.
    pub problems: Vec<String>,
    /// Things that work but limit what REA can do.
    pub notes: Vec<String>,
}

/// One pinned component in the status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComponentState {
    pub id: String,
    pub name: String,
    pub version: String,
    /// The version in the tools folder, if any.
    pub installed: Option<String>,
    /// An install would add or update it.
    pub needed: bool,
    pub download_bytes: u64,
    pub license: String,
}

/// Overrides that look for managed tools beside `install_dir`, unless set already.
fn with_tools(overrides: &Overrides, install_dir: &Path) -> Overrides {
    let mut o = overrides.clone();
    o.tools
        .get_or_insert_with(|| components::tools_dir(install_dir));
    o
}

fn node_ok(found: &Backends) -> bool {
    found
        .node_version
        .as_deref()
        .and_then(node_major)
        .is_some_and(|m| m >= MIN_NODE_MAJOR)
}

/// The components an install would add here, in install order.
pub fn plan(found: &Backends, tools: &Path, overrides: &Overrides) -> Vec<Component> {
    let mut out = Vec::new();
    if !components::SUPPORTED {
        return out;
    }
    if !node_ok(found) && overrides.node.is_none() && !components::NODE.is_current(tools) {
        out.push(components::NODE);
    }
    let managed = components::managed_ghidra(tools);
    let own_ghidra = found.ghidra.is_some() && found.ghidra != managed;
    let other_engine =
        found.ida.is_some() || found.hopper.is_some() || found.kuna.is_some() || own_ghidra;
    let java_on_path = backends::which(if cfg!(windows) { "java.exe" } else { "java" }).is_some();
    if !other_engine && overrides.ghidra.is_none() {
        if !components::JDK.is_current(tools) {
            out.push(components::JDK);
        }
        if !components::GHIDRA.is_current(tools) {
            out.push(components::GHIDRA);
        }
    } else if own_ghidra && found.java_home.is_none() && !java_on_path {
        // Someone's own Ghidra with no JDK to run on: add only the JDK.
        out.push(components::JDK);
    }
    out
}

/// The installed `rea-agents` version in `install_dir`.
pub fn installed_version(install_dir: &Path) -> Option<String> {
    let manifest = install_dir
        .join("node_modules")
        .join(REA_PACKAGE)
        .join("package.json");
    let text = std::fs::read_to_string(manifest).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value["version"].as_str().map(str::to_string)
}

fn rea_script(install_dir: &Path) -> PathBuf {
    install_dir
        .join("node_modules")
        .join(REA_PACKAGE)
        .join("scripts")
        .join("rea.mjs")
}

/// `v22.11.0` to 22.
pub fn node_major(version: &str) -> Option<u32> {
    version
        .trim()
        .trim_start_matches('v')
        .split('.')
        .next()?
        .parse()
        .ok()
}

/// Checks everything, without changing anything.
pub fn status(install_dir: &Path, overrides: &Overrides) -> SetupStatus {
    let overrides = with_tools(overrides, install_dir);
    let found = backends::detect(&overrides);
    status_full(install_dir, &found, &overrides)
}

pub fn status_with(install_dir: &Path, found: &Backends) -> SetupStatus {
    status_full(install_dir, found, &Overrides::default())
}

fn payload_present() -> bool {
    makingrest_payload::Payload::discover().is_ok()
}

fn status_full(install_dir: &Path, found: &Backends, overrides: &Overrides) -> SetupStatus {
    let tools = overrides
        .tools
        .clone()
        .unwrap_or_else(|| components::tools_dir(install_dir));
    // Bundled payload tools need no download and have no managed version stamps.
    let planned = if payload_present() {
        Vec::new()
    } else {
        plan(found, &tools, overrides)
    };
    let states = [components::NODE, components::JDK, components::GHIDRA]
        .iter()
        .map(|c| ComponentState {
            id: c.id.into(),
            name: c.name.into(),
            version: c.version.into(),
            installed: c.installed(&tools),
            needed: planned.contains(c),
            download_bytes: c.size,
            license: c.license.into(),
        })
        .collect();
    let installed = installed_version(install_dir).filter(|_| rea_script(install_dir).is_file());
    let node_ok = found
        .node_version
        .as_deref()
        .and_then(node_major)
        .is_some_and(|m| m >= MIN_NODE_MAJOR);
    let npm = found.node.as_ref().and_then(|n| npm_for(n));
    let mut problems = Vec::new();
    let mut notes = Vec::new();
    match (&found.node, &found.node_version) {
        (None, _) if planned.contains(&components::NODE) => problems.push(format!(
            "Node.js {MIN_NODE_MAJOR} or newer was not found. Install adds Node.js {} to MakingRest's tools folder.",
            components::NODE.version
        )),
        (None, _) => problems.push(format!(
            "Node.js {MIN_NODE_MAJOR} or newer is needed. Install it from nodejs.org, or set [re] node in config.toml to node.exe."
        )),
        (Some(_), Some(v)) if !node_ok => problems.push(format!(
            "Node.js {v} is too old; REA needs {MIN_NODE_MAJOR} or newer."
        )),
        (Some(path), None) => problems.push(format!(
            "{} did not report a version.",
            path.display()
        )),
        _ => {}
    }
    match &installed {
        None => problems.push(format!(
            "REA is not installed. Install puts {REA_PACKAGE} {REA_VERSION} in {}.",
            install_dir.display()
        )),
        Some(v) if v != REA_VERSION => notes.push(format!(
            "REA {v} is installed; MakingRest pins {REA_VERSION}. Install again to change to it."
        )),
        _ => {}
    }
    if found.node.is_some() && npm.is_none() && installed.is_none() {
        problems.push(
            "npm was not found next to Node.js or on PATH, so REA cannot be installed.".into(),
        );
    }
    let engine = found.native_provider().map(str::to_string);
    let adds: Vec<&Component> = planned
        .iter()
        .filter(|c| c.id != components::NODE.id)
        .collect();
    if !adds.is_empty() {
        let bytes: u64 = adds.iter().map(|c| c.size).sum();
        let names: Vec<String> = adds
            .iter()
            .map(|c| format!("{} {}", c.name, c.version))
            .collect();
        notes.push(format!(
            "{}. Install adds {} ({} MB download) to MakingRest's tools folder.",
            if engine.is_none() {
                "No Ghidra, IDA, Hopper, or Kuna found, so native code cannot be decompiled yet"
            } else {
                "Ghidra has no JDK to run on"
            },
            names.join(" and "),
            bytes.div_ceil(1_000_000)
        ));
    } else if engine.is_none() {
        notes.push(
            "No Ghidra, IDA, Hopper, or Kuna found: native decompilation is limited. .NET, JavaScript, Android, and the local views still work. Set [re] ghidra or ida in config.toml if one is installed somewhere unusual.".into(),
        );
    }
    SetupStatus {
        ready: node_ok && installed.is_some(),
        install_dir: install_dir.to_path_buf(),
        pinned: REA_VERSION.to_string(),
        update_available: installed.as_deref().is_some_and(|v| v != REA_VERSION),
        installed,
        node: found.node.clone(),
        node_version: found.node_version.clone(),
        node_ok,
        npm: npm.map(|c| c.describe()),
        ghidra: found.ghidra.clone(),
        ida: found.ida.clone(),
        hopper: found.hopper.clone(),
        kuna: found.kuna.clone(),
        engine,
        java_home: found.java_home.clone(),
        tools_dir: tools,
        components: states,
        problems,
        notes,
    }
}

/// How npm is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpmCommand {
    pub program: PathBuf,
    /// Arguments before npm's own, such as the npm script when `program` is node.
    pub prefix: Vec<String>,
}

impl NpmCommand {
    pub fn describe(&self) -> String {
        let mut text = self.program.display().to_string();
        for arg in &self.prefix {
            text.push(' ');
            text.push_str(arg);
        }
        text
    }
}

/// npm for a Node.js install: its `npm-cli.js` run with that node, which avoids batch
/// file quoting on Windows, or else npm on PATH.
pub fn npm_for(node: &Path) -> Option<NpmCommand> {
    let dir = node.parent()?;
    let candidates = [
        dir.join("node_modules")
            .join("npm")
            .join("bin")
            .join("npm-cli.js"),
        // Unix layout: <prefix>/bin/node and <prefix>/lib/node_modules/npm.
        dir.parent()
            .map(|p| {
                p.join("lib")
                    .join("node_modules")
                    .join("npm")
                    .join("bin")
                    .join("npm-cli.js")
            })
            .unwrap_or_default(),
    ];
    if let Some(script) = candidates.iter().find(|p| p.is_file()) {
        return Some(NpmCommand {
            program: node.to_path_buf(),
            prefix: vec![script.display().to_string()],
        });
    }
    let name = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let beside = dir.join(name);
    let program = if beside.is_file() {
        beside
    } else {
        backends::which(name)?
    };
    Some(NpmCommand {
        program,
        prefix: Vec::new(),
    })
}

/// npm's arguments for installing the pinned package into `prefix`.
pub fn install_args(prefix: &Path) -> Vec<String> {
    vec![
        "install".into(),
        "--prefix".into(),
        prefix.display().to_string(),
        "--no-audit".into(),
        "--no-fund".into(),
        "--omit=dev".into(),
        "--save-exact".into(),
        "--loglevel=error".into(),
        format!("{REA_PACKAGE}@{REA_VERSION}"),
    ]
}

/// Sets up everything reverse engineering needs: Node.js if missing, REA in
/// `install_dir` with npm, and Ghidra with its JDK if no native engine is found. REA is
/// reinstalled only when it is not the pinned version, or with `reinstall`. `progress`
/// gets a line at a time; npm's output also goes to `install.log`.
pub fn install(
    install_dir: &Path,
    overrides: &Overrides,
    reinstall: bool,
    progress: &mut dyn FnMut(&str),
    cancel: &dyn Fn() -> bool,
) -> Result<SetupStatus, String> {
    let overrides = with_tools(overrides, install_dir);
    let tools = overrides.tools.clone().unwrap_or_default();
    let mut found = backends::detect(&overrides);
    let planned = if payload_present() {
        Vec::new()
    } else {
        plan(&found, &tools, &overrides)
    };
    if planned.contains(&components::NODE) {
        components::install(&components::NODE, &tools, progress, cancel)?;
        found = backends::detect(&overrides);
    }
    if !node_ok(&found) {
        return Err(status_full(install_dir, &found, &overrides)
            .problems
            .first()
            .cloned()
            .unwrap_or_else(|| "Node.js was not found".into()));
    }
    let current = installed_version(install_dir).as_deref() == Some(REA_VERSION)
        && rea_script(install_dir).is_file();
    if current && !reinstall {
        progress(&format!("{REA_PACKAGE} {REA_VERSION} is installed"));
    } else {
        let npm = found
            .node
            .as_ref()
            .and_then(|n| npm_for(n))
            .ok_or("npm was not found next to Node.js or on PATH")?;
        progress(&format!(
            "installing {REA_PACKAGE}@{REA_VERSION} into {}",
            install_dir.display()
        ));
        let log_path = install_dir.with_extension("install.log");
        install_with(install_dir, &mut |staging| {
            run_npm(&npm, staging, &log_path, progress, cancel)
        })?;
    }
    for component in planned.iter().filter(|c| c.id != components::NODE.id) {
        components::install(component, &tools, progress, cancel)?;
    }
    let found = backends::detect(&overrides);
    Ok(status_full(install_dir, &found, &overrides))
}

/// The staging and swap around an install step, which fills the folder it is given.
pub fn install_with(
    install_dir: &Path,
    step: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let parent = install_dir
        .parent()
        .ok_or("the install folder has no parent")?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    let staging = install_dir.with_extension("staging");
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|e| format!("could not clear {}: {e}", staging.display()))?;
    }
    std::fs::create_dir_all(&staging)
        .map_err(|e| format!("could not create {}: {e}", staging.display()))?;
    // A package.json of its own stops npm from looking for one in a parent folder.
    std::fs::write(
        staging.join("package.json"),
        "{\n  \"name\": \"makingrest-rea\",\n  \"private\": true,\n  \"description\": \"Managed by MakingRest. Reinstalled from the app or with makingrest re install.\"\n}\n",
    )
    .map_err(|e| format!("could not write to {}: {e}", staging.display()))?;
    if let Err(e) = step(&staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    if !rea_script(&staging).is_file() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "npm finished but {} has no scripts/rea.mjs",
            REA_PACKAGE
        ));
    }
    // Swap: the old install moves aside, the new one takes its place, the old one goes.
    let old = install_dir.with_extension("old");
    if old.exists() {
        let _ = std::fs::remove_dir_all(&old);
    }
    if install_dir.exists() {
        std::fs::rename(install_dir, &old).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging);
            format!(
                "could not replace {}: {e}. Stop any run in RE mode and try again",
                install_dir.display()
            )
        })?;
    }
    if let Err(e) = std::fs::rename(&staging, install_dir) {
        // Put the old one back rather than leave nothing.
        if old.exists() {
            let _ = std::fs::rename(&old, install_dir);
        }
        return Err(format!("could not move the new install into place: {e}"));
    }
    if old.exists() {
        let _ = std::fs::remove_dir_all(&old);
    }
    Ok(())
}

fn run_npm(
    npm: &NpmCommand,
    prefix: &Path,
    log_path: &Path,
    progress: &mut dyn FnMut(&str),
    cancel: &dyn Fn() -> bool,
) -> Result<(), String> {
    let mut log = std::fs::File::create(log_path).ok();
    let mut command = Command::new(&npm.program);
    command
        .args(&npm.prefix)
        .args(install_args(prefix))
        .current_dir(prefix)
        .env("npm_config_update_notifier", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start npm ({}): {e}", npm.describe()))?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        }));
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        }));
    }
    drop(tx);
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    let mut tail: Vec<String> = Vec::new();
    let status = loop {
        while let Ok(line) = rx.try_recv() {
            if let Some(log) = log.as_mut() {
                let _ = writeln!(log, "{line}");
            }
            progress(&line);
            tail.push(line);
            if tail.len() > 12 {
                tail.remove(0);
            }
        }
        if cancel() || Instant::now() > deadline {
            crate::mcp::kill_tree(&mut child);
            let _ = child.wait();
            return Err(if cancel() {
                "the install was cancelled; the previous REA, if any, is unchanged".into()
            } else {
                format!(
                    "npm took longer than {} minutes",
                    INSTALL_TIMEOUT.as_secs() / 60
                )
            });
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("lost track of npm: {e}")),
        }
    };
    for reader in readers {
        let _ = reader.join();
    }
    for line in rx.try_iter() {
        if let Some(log) = log.as_mut() {
            let _ = writeln!(log, "{line}");
        }
        progress(&line);
        tail.push(line);
    }
    if status.success() {
        Ok(())
    } else {
        let last: Vec<&String> = tail.iter().rev().take(6).rev().collect();
        Err(format!(
            "npm failed ({status}). Its last lines:\n{}\nThe full output is in {}",
            last.iter()
                .map(|l| l.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            log_path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_install(dir: &Path, version: &str) {
        let pkg = dir.join("node_modules").join(REA_PACKAGE);
        std::fs::create_dir_all(pkg.join("scripts")).unwrap();
        std::fs::write(pkg.join("scripts").join("rea.mjs"), "// rea").unwrap();
        std::fs::write(
            pkg.join("package.json"),
            format!("{{\"name\": \"{REA_PACKAGE}\", \"version\": \"{version}\"}}"),
        )
        .unwrap();
    }

    fn with_node(version: &str) -> Backends {
        Backends {
            node: Some(PathBuf::from("C:/nodejs/node.exe")),
            node_version: Some(version.into()),
            ..Backends::default()
        }
    }

    #[test]
    fn status_says_what_is_missing_and_what_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("rea");
        let none = status_with(&install, &Backends::default());
        assert!(!none.ready);
        assert!(
            none.problems
                .iter()
                .any(|p| p.contains("Node.js 20 or newer"))
        );
        assert!(
            none.problems
                .iter()
                .any(|p| p.contains("REA is not installed"))
        );
        assert!(none.notes.iter().any(|n| n.contains("No Ghidra")));

        let old = status_with(&install, &with_node("v18.19.0"));
        assert!(!old.node_ok);
        assert!(old.problems.iter().any(|p| p.contains("too old")));

        fake_install(&install, REA_VERSION);
        let mut found = with_node("v22.11.0");
        found.ghidra = Some(PathBuf::from("C:/ghidra"));
        let ready = status_with(&install, &found);
        assert!(ready.ready, "{:?}", ready.problems);
        assert_eq!(ready.installed.as_deref(), Some(REA_VERSION));
        assert!(!ready.update_available);
        assert_eq!(ready.engine.as_deref(), Some("ghidra"));
        assert!(ready.problems.is_empty());

        fake_install(&install, "7.0.0");
        let stale = status_with(&install, &found);
        assert!(stale.ready);
        assert!(stale.update_available);
        assert!(stale.notes.iter().any(|n| n.contains("pins")));
    }

    #[test]
    fn node_versions_and_npm_arguments() {
        assert_eq!(node_major("v22.11.0"), Some(22));
        assert_eq!(node_major("20.0.0\n"), Some(20));
        assert_eq!(node_major("garbage"), None);
        let args = install_args(Path::new("C:/x/rea.staging"));
        assert!(args.contains(&format!("{REA_PACKAGE}@{REA_VERSION}")));
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--prefix" && w[1].ends_with("rea.staging"))
        );
        assert!(args.contains(&"--save-exact".to_string()));

        let dir = tempfile::tempdir().unwrap();
        let node = dir.path().join("node.exe");
        std::fs::write(&node, "").unwrap();
        let script = dir.path().join("node_modules/npm/bin/npm-cli.js");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "").unwrap();
        let npm = npm_for(&node).unwrap();
        assert_eq!(npm.program, node);
        assert!(npm.prefix[0].ends_with("npm-cli.js"));
    }

    #[test]
    fn an_install_replaces_the_old_one_only_when_it_completes() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("tools").join("rea");
        install_with(&install, &mut |staging| {
            fake_install(staging, "7.0.0");
            Ok(())
        })
        .unwrap();
        assert_eq!(installed_version(&install).as_deref(), Some("7.0.0"));
        assert!(install.join("package.json").is_file());

        // A failing step leaves the working install alone.
        let err = install_with(&install, &mut |_| Err("network down".into())).unwrap_err();
        assert_eq!(err, "network down");
        assert_eq!(installed_version(&install).as_deref(), Some("7.0.0"));
        // So does a step that installs nothing usable.
        let err = install_with(&install, &mut |_| Ok(())).unwrap_err();
        assert!(err.contains("no scripts/rea.mjs"));
        assert_eq!(installed_version(&install).as_deref(), Some("7.0.0"));

        install_with(&install, &mut |staging| {
            fake_install(staging, REA_VERSION);
            Ok(())
        })
        .unwrap();
        assert_eq!(installed_version(&install).as_deref(), Some(REA_VERSION));
        assert!(!install.with_extension("staging").exists());
        assert!(!install.with_extension("old").exists());
    }
}
