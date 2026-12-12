//! What MakingRest installs next to REA so reverse engineering works with nothing else
//! set up: a portable Node.js when the machine has none new enough, and Ghidra with the
//! JDK it runs on when no native engine is found.
//!
//! Each component is pinned to one version and its SHA-256, downloaded with the system's
//! `curl`, checked, and unpacked with the system's `tar` into the managed tools folder
//! (`%LOCALAPPDATA%\MakingRest\tools`). Like REA, an install goes to a staging folder and
//! replaces the old one only when it is complete. Nothing is installed system wide: no
//! PATH, registry, or JAVA_HOME changes. MakingRest passes the paths to REA itself.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A pinned download that unpacks to one folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Component {
    /// The folder under the tools folder, and the id in status output.
    pub id: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub url: &'static str,
    pub file: &'static str,
    pub sha256: &'static str,
    /// The download's size in bytes.
    pub size: u64,
    pub license: &'static str,
}

pub const NODE: Component = Component {
    id: "node",
    name: "Node.js",
    version: "26.15.0",
    url: "https://nodejs.org/dist/v26.15.0/node-v26.15.0-win-x64.zip",
    file: "node-v26.15.0-win-x64.zip",
    sha256: "879421a4c4fc4c77a55c8e12ac1e1dadb3c4d4a52292d89d86a853468ba97f53",
    size: 41_178_511,
    license: "MIT",
};

pub const JDK: Component = Component {
    id: "jdk",
    name: "Eclipse Temurin JDK",
    version: "25.0.5.1+2",
    url: "https://github.com/adoptium/temurin25-binaries/releases/download/jdk-25.0.5.1%2B2/OpenJDK25U-jdk_x64_windows_hotspot_25.0.5.1_2.zip",
    file: "OpenJDK25U-jdk_x64_windows_hotspot_25.0.5.1_2.zip",
    sha256: "849d380ab0a64d9098e7d3a2de28beb73841c3b255c8284f019ccd8748c5eb5b",
    size: 141_295_462,
    license: "GPL-2.0 with the Classpath Exception",
};

pub const GHIDRA: Component = Component {
    id: "ghidra",
    name: "Ghidra",
    version: "12.2",
    url: "https://github.com/NationalSecurityAgency/ghidra/releases/download/Ghidra_12.2_build/ghidra_12.2_PUBLIC_20261016.zip",
    file: "ghidra_12.2_PUBLIC_20261016.zip",
    sha256: "2c2cd776db3c1f6a097ba418922378ac3649cadd5e844a6f5f088ae628a7be67",
    size: 569_712_708,
    license: "Apache-2.0",
};

/// The file in each component's folder that records the version installed there.
const VERSION_FILE: &str = ".makingrest-version";
/// The longest one download may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(90 * 60);

/// Whether MakingRest can install the components here. The pinned builds are for
/// 64-bit Windows; elsewhere people install Node.js, Ghidra, and a JDK themselves.
pub const SUPPORTED: bool = cfg!(all(windows, target_arch = "x86_64"));

/// The managed tools folder: the parent of the REA install folder.
pub fn tools_dir(install_dir: &Path) -> PathBuf {
    install_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| install_dir.to_path_buf())
}

impl Component {
    pub fn dir(&self, tools: &Path) -> PathBuf {
        tools.join(self.id)
    }

    /// The version in the managed folder, if any.
    pub fn installed(&self, tools: &Path) -> Option<String> {
        let text = std::fs::read_to_string(self.dir(tools).join(VERSION_FILE)).ok()?;
        Some(text.trim().to_string()).filter(|v| !v.is_empty())
    }

    pub fn is_current(&self, tools: &Path) -> bool {
        self.installed(tools).as_deref() == Some(self.version)
    }

    pub fn describe(&self) -> String {
        format!(
            "{} {} ({} MB)",
            self.name,
            self.version,
            self.size.div_ceil(1_000_000)
        )
    }
}

/// node.exe in the managed folder.
pub fn managed_node(tools: &Path) -> Option<PathBuf> {
    let dir = NODE.dir(tools);
    [dir.join("node.exe"), dir.join("bin").join("node")]
        .into_iter()
        .find(|p| p.is_file())
}

/// The managed JDK's home folder.
pub fn managed_java_home(tools: &Path) -> Option<PathBuf> {
    let dir = JDK.dir(tools);
    let java = if cfg!(windows) { "java.exe" } else { "java" };
    dir.join("bin").join(java).is_file().then_some(dir)
}

/// The managed Ghidra folder.
pub fn managed_ghidra(tools: &Path) -> Option<PathBuf> {
    let dir = GHIDRA.dir(tools);
    crate::backends::is_ghidra(&dir).then_some(dir)
}

/// Downloads, checks, and unpacks `component` into `tools/<id>`, replacing what is there
/// only once the new copy is complete.
pub fn install(
    component: &Component,
    tools: &Path,
    progress: &mut dyn FnMut(&str),
    cancel: &dyn Fn() -> bool,
) -> Result<(), String> {
    if !SUPPORTED {
        return Err(format!(
            "MakingRest installs {} itself only on 64-bit Windows; install it yourself and set its path under [re] in config.toml",
            component.name
        ));
    }
    let downloads = tools.join("downloads");
    std::fs::create_dir_all(&downloads)
        .map_err(|e| format!("could not create {}: {e}", downloads.display()))?;
    let archive = downloads.join(component.file);
    let have = archive.is_file() && sha256_file(&archive).ok().as_deref() == Some(component.sha256);
    if !have {
        progress(&format!("downloading {}", component.describe()));
        let part = downloads.join(format!("{}.part", component.file));
        download(component, &part, progress, cancel)?;
        progress(&format!("checking {}", component.file));
        let digest = sha256_file(&part)?;
        if digest != component.sha256 {
            let _ = std::fs::remove_file(&part);
            return Err(format!(
                "{} did not match its pinned SHA-256 (got {digest}); it was deleted and nothing was installed",
                component.file
            ));
        }
        std::fs::rename(&part, &archive)
            .map_err(|e| format!("could not keep {}: {e}", archive.display()))?;
    }

    progress(&format!(
        "unpacking {} {}",
        component.name, component.version
    ));
    let target = component.dir(tools);
    let staging = target.with_extension("staging");
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|e| format!("could not clear {}: {e}", staging.display()))?;
    }
    std::fs::create_dir_all(&staging)
        .map_err(|e| format!("could not create {}: {e}", staging.display()))?;
    let unpacked = unpack(&archive, &staging, cancel).and_then(|()| single_root(&staging));
    let root = match unpacked {
        Ok(root) => root,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    std::fs::write(root.join(VERSION_FILE), component.version)
        .map_err(|e| format!("could not write to {}: {e}", root.display()))?;

    let old = target.with_extension("old");
    if old.exists() {
        let _ = std::fs::remove_dir_all(&old);
    }
    if target.exists() {
        std::fs::rename(&target, &old).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging);
            format!(
                "could not replace {}: {e}. Stop any run in RE mode and try again",
                target.display()
            )
        })?;
    }
    if let Err(e) = std::fs::rename(&root, &target) {
        if old.exists() {
            let _ = std::fs::rename(&old, &target);
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("could not move {} into place: {e}", component.name));
    }
    let _ = std::fs::remove_dir_all(&staging);
    if old.exists() {
        let _ = std::fs::remove_dir_all(&old);
    }
    let _ = std::fs::remove_file(&archive);
    progress(&format!(
        "{} {} is in {}",
        component.name,
        component.version,
        target.display()
    ));
    Ok(())
}

/// The folder a zip unpacked to: its one top-level folder, or the staging folder itself.
fn single_root(staging: &Path) -> Result<PathBuf, String> {
    let entries: Vec<PathBuf> = std::fs::read_dir(staging)
        .map_err(|e| format!("could not read {}: {e}", staging.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    match entries.as_slice() {
        [] => Err("the archive was empty".into()),
        [only] if only.is_dir() => Ok(only.clone()),
        _ => Ok(staging.to_path_buf()),
    }
}

/// A system tool, preferring the copy Windows ships over others on PATH (Git's tar, for
/// one, cannot read zip files).
fn system_tool(name: &str) -> PathBuf {
    if cfg!(windows)
        && let Some(root) = std::env::var_os("SystemRoot")
    {
        let path = PathBuf::from(root)
            .join("System32")
            .join(format!("{name}.exe"));
        if path.is_file() {
            return path;
        }
    }
    PathBuf::from(name)
}

fn hidden(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let _ = command;
}

fn download(
    component: &Component,
    part: &Path,
    progress: &mut dyn FnMut(&str),
    cancel: &dyn Fn() -> bool,
) -> Result<(), String> {
    let _ = std::fs::remove_file(part);
    let mut command = Command::new(system_tool("curl"));
    command
        .args([
            "--location",
            "--fail",
            "--silent",
            "--show-error",
            "--retry",
            "3",
            "--retry-delay",
            "2",
            // Give up on a stalled connection rather than wait out the whole timeout.
            "--speed-limit",
            "2048",
            "--speed-time",
            "120",
            "--output",
        ])
        .arg(part)
        .arg(component.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hidden(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start curl to download {}: {e}", component.name))?;
    let deadline = Instant::now() + DOWNLOAD_TIMEOUT;
    let total_mb = component.size.div_ceil(1_000_000);
    let mut shown = 0u64;
    let status = loop {
        if cancel() || Instant::now() > deadline {
            crate::mcp::kill_tree(&mut child);
            let _ = child.wait();
            let _ = std::fs::remove_file(part);
            return Err(if cancel() {
                format!("the {} download was cancelled", component.name)
            } else {
                format!(
                    "the {} download took longer than {} minutes",
                    component.name,
                    DOWNLOAD_TIMEOUT.as_secs() / 60
                )
            });
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let got = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
                // A line at each tenth of the way.
                let tenth = got * 10 / component.size.max(1);
                if tenth > shown && tenth < 10 {
                    shown = tenth;
                    progress(&format!(
                        "  {} MB of {total_mb} MB",
                        got.div_ceil(1_000_000)
                    ));
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(e) => return Err(format!("lost track of curl: {e}")),
        }
    };
    if status.success() {
        return Ok(());
    }
    let mut err = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut err);
    }
    let _ = std::fs::remove_file(part);
    Err(format!(
        "could not download {} from {}: {}",
        component.name,
        component.url,
        err.trim()
    ))
}

fn unpack(archive: &Path, into: &Path, cancel: &dyn Fn() -> bool) -> Result<(), String> {
    let mut command = Command::new(system_tool("tar"));
    command
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hidden(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start tar to unpack {}: {e}", archive.display()))?;
    let status = loop {
        if cancel() {
            crate::mcp::kill_tree(&mut child);
            let _ = child.wait();
            return Err("the install was cancelled".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("lost track of tar: {e}")),
        }
    };
    if status.success() {
        return Ok(());
    }
    let mut err = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut err);
    }
    Err(format!(
        "could not unpack {}: {}",
        archive.display(),
        err.trim()
    ))
}

/// The SHA-256 of a file, in lowercase hex.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_are_well_formed() {
        for c in [NODE, JDK, GHIDRA] {
            assert_eq!(c.sha256.len(), 64, "{}", c.id);
            assert!(c.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(c.url.starts_with("https://"));
            assert!(c.url.ends_with(".zip"));
            assert!(c.size > 1_000_000);
        }
        assert_eq!(GHIDRA.describe(), "Ghidra 12.2 (570 MB)");
    }

    #[test]
    fn managed_paths_and_versions() {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path();
        assert_eq!(tools_dir(&tools.join("rea")), tools);
        assert!(managed_node(tools).is_none());
        assert!(GHIDRA.installed(tools).is_none());

        let ghidra = GHIDRA.dir(tools);
        std::fs::create_dir_all(ghidra.join("support")).unwrap();
        std::fs::write(ghidra.join("support").join("analyzeHeadless.bat"), "").unwrap();
        std::fs::write(ghidra.join("support").join("analyzeHeadless"), "").unwrap();
        std::fs::write(ghidra.join(VERSION_FILE), "12.1\n").unwrap();
        assert_eq!(managed_ghidra(tools), Some(ghidra.clone()));
        assert_eq!(GHIDRA.installed(tools).as_deref(), Some("12.1"));
        assert!(!GHIDRA.is_current(tools));
        std::fs::write(ghidra.join(VERSION_FILE), GHIDRA.version).unwrap();
        assert!(GHIDRA.is_current(tools));

        let java = if cfg!(windows) { "java.exe" } else { "java" };
        std::fs::create_dir_all(JDK.dir(tools).join("bin")).unwrap();
        std::fs::write(JDK.dir(tools).join("bin").join(java), "").unwrap();
        assert_eq!(managed_java_home(tools), Some(JDK.dir(tools)));
    }

    #[test]
    fn a_zip_unpacks_to_its_one_folder() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("x.staging");
        std::fs::create_dir_all(staging.join("ghidra_12.2_PUBLIC")).unwrap();
        assert_eq!(
            single_root(&staging).unwrap(),
            staging.join("ghidra_12.2_PUBLIC")
        );
        std::fs::write(staging.join("README"), "").unwrap();
        assert_eq!(single_root(&staging).unwrap(), staging);
        let file = dir.path().join("f");
        std::fs::write(&file, "abc").unwrap();
        assert_eq!(
            sha256_file(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// Unpacks a real zip with the system tar, the way an install does.
    #[cfg(windows)]
    #[test]
    fn the_system_tar_unpacks_a_zip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src").join("pkg");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), "hello").unwrap();
        let zip = dir.path().join("pkg.zip");
        let made = Command::new(system_tool("tar"))
            .arg("-a")
            .arg("-cf")
            .arg(&zip)
            .arg("-C")
            .arg(dir.path().join("src"))
            .arg("pkg")
            .status()
            .unwrap();
        assert!(made.success());
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        unpack(&zip, &out, &|| false).unwrap();
        let root = single_root(&out).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "hello"
        );
    }
}
