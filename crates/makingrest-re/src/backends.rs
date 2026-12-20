//! Finding what reverse engineering can use on this machine: Node.js, the managed REA
//! install, and a native analysis engine (Ghidra, IDA, Hopper, or Kuna). A path set in
//! the config always wins over detection.

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Paths a person set in the config, each one overriding detection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub node: Option<PathBuf>,
    pub ghidra: Option<PathBuf>,
    pub ida: Option<PathBuf>,
    pub hopper: Option<PathBuf>,
    pub kuna: Option<PathBuf>,
    /// The managed tools folder, where MakingRest puts the Node.js, JDK, and Ghidra it
    /// installs. Defaults to the one beside the default REA install.
    pub tools: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Backends {
    pub node: Option<PathBuf>,
    pub node_version: Option<String>,
    pub ghidra: Option<PathBuf>,
    pub ida: Option<PathBuf>,
    pub hopper: Option<PathBuf>,
    pub kuna: Option<PathBuf>,
    /// The JDK Ghidra runs on: MakingRest's own, else JAVA_HOME.
    pub java_home: Option<PathBuf>,
}

impl Backends {
    /// The native engine REA should use, best first, as REA's provider id.
    pub fn native_provider(&self) -> Option<&'static str> {
        if self.ida.is_some() {
            Some("ida")
        } else if self.ghidra.is_some() {
            Some("ghidra")
        } else if self.hopper.is_some() {
            Some("hopper")
        } else if self.kuna.is_some() {
            Some("kuna")
        } else {
            None
        }
    }

    /// Environment variables that point REA at the engines found.
    pub fn rea_env(&self) -> Vec<(String, String)> {
        let mut env = Vec::new();
        if let Some(g) = &self.ghidra {
            env.push(("GHIDRA_INSTALL_DIR".into(), g.display().to_string()));
            // Ghidra finds its JDK through JAVA_HOME or PATH; set both for this process
            // only, so a managed JDK works without a system install.
            if let Some(java) = &self.java_home {
                env.push(("JAVA_HOME".into(), java.display().to_string()));
                let mut path = std::ffi::OsString::from(java.join("bin"));
                if let Some(old) = std::env::var_os("PATH") {
                    path.push(if cfg!(windows) { ";" } else { ":" });
                    path.push(old);
                }
                env.push(("PATH".into(), path.to_string_lossy().into_owned()));
            }
        }
        if let Some(h) = &self.hopper {
            env.push(("HOPPER_LAUNCHER_PATH".into(), h.display().to_string()));
        }
        if let Some(i) = &self.ida {
            env.push(("IDADIR".into(), i.display().to_string()));
        }
        if let Some(p) = self.native_provider() {
            env.push(("REA_ANALYSIS_PROVIDER".into(), p.into()));
        }
        env
    }
}

fn payload_entry(
    payload: &makingrest_payload::Payload,
    id: &str,
    want_dir: bool,
) -> Option<PathBuf> {
    let entry = payload.manifest().entries.get(id)?;
    let path = if want_dir {
        payload.payload_dir().join(&entry.path)
    } else {
        payload.payload_dir().join(&entry.entry)
    };
    path.exists().then_some(path)
}

pub fn detect(overrides: &Overrides) -> Backends {
    let tools = overrides
        .tools
        .clone()
        .unwrap_or_else(|| crate::components::tools_dir(&crate::default_install_dir()));
    let payload = makingrest_payload::Payload::discover().ok();
    let payload_node = payload
        .as_ref()
        .and_then(|p| payload_entry(p, "node", false))
        .filter(|p| p.is_file());
    let payload_ghidra = payload
        .as_ref()
        .and_then(|p| payload_entry(p, "ghidra", true))
        .filter(|p| is_ghidra(p));
    let payload_jdk = payload
        .as_ref()
        .and_then(|p| payload_entry(p, "jdk", true))
        .filter(|p| {
            p.join("bin")
                .join(if cfg!(windows) { "java.exe" } else { "java" })
                .is_file()
        });
    let mut node = overrides.node.clone().filter(|p| p.is_file());
    if node.is_none() {
        // A bundled payload is the authority when present: no PATH probe.
        node = payload_node;
    }
    if node.is_none() {
        node = which(if cfg!(windows) { "node.exe" } else { "node" }).or_else(find_node);
    }
    let mut node_version = node.as_ref().and_then(|n| run_version(n, &["--version"]));
    // The Node.js MakingRest installed, when the machine's own is missing or too old.
    let usable = node_version
        .as_deref()
        .and_then(crate::setup::node_major)
        .is_some_and(|m| m >= crate::setup::MIN_NODE_MAJOR);
    if !usable
        && overrides.node.is_none()
        && let Some(managed) = crate::components::managed_node(&tools)
    {
        node_version = run_version(&managed, &["--version"]);
        node = Some(managed);
    }
    let ghidra = overrides
        .ghidra
        .clone()
        .filter(|p| is_ghidra(p))
        .or(payload_ghidra)
        .or_else(|| crate::components::managed_ghidra(&tools))
        .or_else(find_ghidra);
    let java_home = payload_jdk
        .or_else(|| crate::components::managed_java_home(&tools))
        .or_else(|| {
            let home = PathBuf::from(std::env::var_os("JAVA_HOME")?);
            let java = if cfg!(windows) { "java.exe" } else { "java" };
            home.join("bin").join(java).is_file().then_some(home)
        });
    Backends {
        node,
        node_version,
        java_home,
        ghidra,
        ida: overrides
            .ida
            .clone()
            .filter(|p| is_ida(p))
            .or_else(find_ida),
        hopper: overrides
            .hopper
            .clone()
            .filter(|p| p.exists())
            .or_else(find_hopper),
        kuna: overrides
            .kuna
            .clone()
            .filter(|p| p.exists())
            .or_else(|| which(if cfg!(windows) { "kuna.exe" } else { "kuna" })),
    }
}

/// Node.js where installers put it, for when PATH does not have it yet (an app started
/// before Node.js was installed keeps its old PATH).
fn find_node() -> Option<PathBuf> {
    let mut places = Vec::new();
    for var in ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"] {
        if let Some(root) = std::env::var_os(var).map(PathBuf::from) {
            places.push(root.join("nodejs").join("node.exe"));
            places.push(root.join("Programs").join("nodejs").join("node.exe"));
        }
    }
    // nvm-windows points this link at the active version.
    if let Some(link) = std::env::var_os("NVM_SYMLINK").map(PathBuf::from) {
        places.push(link.join("node.exe"));
    }
    if !cfg!(windows) {
        places.push(PathBuf::from("/usr/local/bin/node"));
        places.push(PathBuf::from("/opt/homebrew/bin/node"));
    }
    places.into_iter().find(|p| p.is_file())
}

/// A program on PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Runs `program args` and returns the first line of its output, giving up after five
/// seconds.
pub fn run_version(program: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    use std::io::Read;
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    out.lines()
        .next()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
}

pub(crate) fn is_ghidra(dir: &Path) -> bool {
    let support = dir.join("support");
    support.join("analyzeHeadless.bat").is_file() || support.join("analyzeHeadless").is_file()
}

fn is_ida(dir: &Path) -> bool {
    [
        "ida64.exe",
        "ida.exe",
        "idat64.exe",
        "idat.exe",
        "ida64",
        "idat64",
        "ida",
    ]
    .iter()
    .any(|n| dir.join(n).is_file())
}

/// Folders under `root` whose names start with `prefix` (case ignored), newest name last.
fn children_starting(root: &Path, prefix: &str) -> Vec<PathBuf> {
    let prefix = prefix.to_ascii_lowercase();
    let mut found: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with(&prefix)
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

fn search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for var in [
        "ProgramFiles",
        "ProgramW6432",
        "ProgramFiles(x86)",
        "LOCALAPPDATA",
    ] {
        if let Some(v) = std::env::var_os(var) {
            roots.push(PathBuf::from(v));
        }
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let home = PathBuf::from(home);
        roots.push(home.join("tools"));
        roots.push(home.clone());
    }
    if cfg!(windows) {
        roots.push(PathBuf::from("C:\\"));
        roots.push(PathBuf::from("C:\\tools"));
    } else {
        roots.push(PathBuf::from("/opt"));
        roots.push(PathBuf::from("/usr/local"));
        roots.push(PathBuf::from("/Applications"));
    }
    roots
}

fn find_ghidra() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("GHIDRA_INSTALL_DIR").map(PathBuf::from)
        && is_ghidra(&dir)
    {
        return Some(dir);
    }
    for root in search_roots() {
        for dir in children_starting(&root, "ghidra").into_iter().rev() {
            if is_ghidra(&dir) {
                return Some(dir);
            }
            // A zip often unpacks to ghidra_x/ghidra_x_PUBLIC.
            for inner in children_starting(&dir, "ghidra").into_iter().rev() {
                if is_ghidra(&inner) {
                    return Some(inner);
                }
            }
        }
    }
    None
}

fn find_ida() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("IDADIR").map(PathBuf::from)
        && is_ida(&dir)
    {
        return Some(dir);
    }
    for root in search_roots() {
        for dir in children_starting(&root, "ida").into_iter().rev() {
            if is_ida(&dir) {
                return Some(dir);
            }
            let mac = dir.join("Contents").join("MacOS");
            if is_ida(&mac) {
                return Some(mac);
            }
        }
    }
    None
}

fn find_hopper() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HOPPER_LAUNCHER_PATH").map(PathBuf::from)
        && p.exists()
    {
        return Some(p);
    }
    [
        "/Applications/Hopper Disassembler v4.app/Contents/MacOS/hopper",
        "/Applications/Hopper Disassembler.app/Contents/MacOS/hopper",
        "/opt/hopper-v4/bin/Hopper",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_win_when_they_point_at_a_real_install() {
        let dir = tempfile::tempdir().unwrap();
        let ghidra = dir.path().join("ghidra_11.4_PUBLIC");
        std::fs::create_dir_all(ghidra.join("support")).unwrap();
        std::fs::write(ghidra.join("support").join("analyzeHeadless.bat"), "").unwrap();
        let ida = dir.path().join("IDA Pro 9");
        std::fs::create_dir_all(&ida).unwrap();
        std::fs::write(ida.join("ida64.exe"), "").unwrap();
        let found = detect(&Overrides {
            ghidra: Some(ghidra.clone()),
            ida: Some(ida.clone()),
            ..Overrides::default()
        });
        assert_eq!(found.ghidra.as_deref(), Some(ghidra.as_path()));
        assert_eq!(found.ida.as_deref(), Some(ida.as_path()));
        assert_eq!(found.native_provider(), Some("ida"));
        let env = found.rea_env();
        assert!(env.iter().any(|(k, _)| k == "GHIDRA_INSTALL_DIR"));
        assert!(env.contains(&("REA_ANALYSIS_PROVIDER".into(), "ida".into())));
        // An override that is not an install is ignored.
        let bad = detect(&Overrides {
            ghidra: Some(dir.path().join("nope")),
            ..Overrides::default()
        });
        assert_ne!(
            bad.ghidra.as_deref(),
            Some(dir.path().join("nope").as_path())
        );
    }
}
